//! Controls for the selected settings tab. Every row gets its default from
//! the same Settings instance used when creating a new profile.
use super::{hex, parse_days, plural_days, reminder_label, zoom_slider, REMINDER_CHOICES};
use crate::customize::{self, LayoutItem, NoteNav, SidebarLayout, TaskNav, Tool};
use crate::icons::{self, Icon};
use crate::model::{
    CalendarView, ImageDisplay, ImageStorage, Settings, Smart, SortBy, ThemeChoice, ViewMode, CALENDAR_HOUR_HEIGHT, IMAGE_MAX_HEIGHT, IMAGE_WIDTH_PCT,
    LIST_COLORS, MAX_REMINDER_SNOOZE_MIN,
};
use crate::fonts::{self, Area, Choice, Preset};
use crate::notes::format::Kind;
use crate::theme;
use eframe::egui::{self, Response, RichText, Ui};
use std::path::Path;

/// Width of the label column (label plus reset arrow). Every group on every
/// page uses the same width, so the controls line up in one column.
pub(super) fn label_column(ui: &Ui) -> f32 {
    (ui.available_width() * 0.45).min(206.0)
}

pub(super) fn group(ui: &mut Ui, title: &str, rows: impl FnOnce(&mut Ui)) {
    ui.add_space(8.0);
    ui.label(RichText::new(title).font(theme::bold(15.0)));
    ui.add_space(2.0);
    egui::Grid::new(title)
        .num_columns(2)
        .min_col_width(label_column(ui))
        .min_row_height(26.0)
        .spacing([12.0, 6.0])
        .show(ui, rows);
    ui.add_space(4.0);
}

fn row<T: PartialEq>(
    ui: &mut Ui,
    label: &str,
    value: &mut T,
    default: T,
    edit: impl FnOnce(&mut Ui, &mut T) -> Response,
) {
    let caption = ui.horizontal(|ui| {
        let caption = ui.label(label);
        if reset_arrow(ui, label, *value != default) { *value = default; }
        caption
    }).inner;
    edit(ui, value).labelled_by(caption.id);
    ui.end_row();
}

pub(super) fn reset_arrow(ui: &mut Ui, label: &str, changed: bool) -> bool {
    // Reserve the same space in both states so neighboring controls stay put.
    let (_, rect) = ui.allocate_space(egui::vec2(22.0, 22.0));
    if !changed { return false; }
    let id = egui::Id::new(("settings.reset", label));
    let response = ui.interact(rect, id, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), format!("Reset {label}")));
    let active = response.hovered() || response.has_focus();
    let style = ui.style().interact(&response);
    if active { ui.painter().rect_filled(rect, 4, style.weak_bg_fill); }
    let tint = if active { style.fg_stroke.color } else { ui.visuals().weak_text_color() };
    let stroke = egui::Stroke::new(1.4, tint);
    let p = |x, y| rect.center() + egui::vec2(x, y);
    let painter = ui.painter();
    painter.line_segment([p(-6.0, -3.0), p(1.0, -3.0)], stroke);
    painter.line_segment([p(-6.0, -3.0), p(-2.0, -7.0)], stroke);
    painter.line_segment([p(-6.0, -3.0), p(-2.0, 1.0)], stroke);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [p(1.0, -3.0), p(8.0, -3.0), p(8.0, 5.0), p(1.0, 5.0)], false, egui::Color32::TRANSPARENT, stroke,
    ));
    painter.line_segment([p(1.0, 5.0), p(-1.0, 5.0)], stroke);
    response.on_hover_ui(|ui| { ui.label(format!("Restore the default for {label}")); }).clicked()
}

pub(super) fn toggle(ui: &mut Ui, label: &str, value: &mut bool, default: bool) {
    toggle_help(ui, label, value, default, None, None);
}

/// A toggle with a tooltip, and greyed out with `blocked` saying why.
pub(super) fn toggle_help(ui: &mut Ui, label: &str, value: &mut bool, default: bool, help: Option<&str>, blocked: Option<&str>) {
    row(ui, label, value, default, |ui, v| {
        let text = if *v { "On" } else { "Off" };
        let response = ui.add_enabled(blocked.is_none(), egui::Checkbox::new(v, text));
        let response = match blocked {
            Some(why) => response.on_disabled_hover_text(why),
            None => response,
        };
        match help {
            Some(help) => response.on_hover_text(help),
            None => response,
        }
    });
}

fn choice<T: Copy + PartialEq>(
    ui: &mut Ui,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
) -> Response {
    egui::ComboBox::from_id_salt(ui.next_auto_id())
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, label(option));
            }
        })
        .response
}

fn number<T: egui::emath::Numeric>(
    ui: &mut Ui,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    suffix: &str,
    speed: f64,
) -> Response {
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .clamp_existing_to_range(false)
            .speed(speed)
            .suffix(suffix),
    )
}

/// `integrated_now`: the open window uses the integrated title bar.
pub(super) fn general(ui: &mut Ui, s: &mut Settings, d: &Settings, integrated_now: bool) {
    group(ui, "Appearance", |ui| {
        row(ui, "Theme", &mut s.theme, d.theme, |ui, v| {
            use ThemeChoice::*;
            choice(ui, v, &[System, Light, Dark], |t| match t {
                System => "System",
                Light => "Light",
                Dark => "Dark",
            })
        });
        row(ui, "Accent colour", &mut s.accent, d.accent, |ui, v| {
            ui.horizontal(|ui| {
                egui::widgets::color_picker::color_edit_button_srgb(ui, v).on_hover_text("Custom colour");
                ui.menu_button("Presets", |ui| {
                    for colour in LIST_COLORS {
                        if ui
                            .selectable_label(*v == colour, RichText::new(hex(colour)).color(theme::rgb(colour)))
                            .clicked()
                        {
                            *v = colour;
                            ui.close();
                        }
                    }
                });
            })
            .response
        });
        row(ui, "Zoom", &mut s.zoom, d.zoom, zoom_slider);
        row(ui, "Sidebar width", &mut s.sidebar_width, d.sidebar_width, |ui, v| {
            number(ui, v, 160.0..=420.0, " pt", 1.0)
        });
        toggle(ui, "Standard title bar", &mut s.standard_title_bar, d.standard_title_bar);
        if s.standard_title_bar == integrated_now {
            ui.label("");
            ui.label(RichText::new("Applies when you reopen Magnetite").small().color(ui.visuals().weak_text_color()));
            ui.end_row();
        }
    });
    group(ui, "Interaction", |ui| {
        toggle(ui, "Tool tips", &mut s.tool_tips, d.tool_tips);
        row(ui, "Hover delay", &mut s.tooltip_delay_ms, d.tooltip_delay_ms, |ui, value| {
            ui.add_enabled_ui(s.tool_tips, |ui| {
                number(ui, value, crate::model::TOOLTIP_DELAY_MS, " ms", 10.0)
                    .on_hover_text("How long the pointer rests on a control before help appears.")
            }).inner
        });
    });
}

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
pub(super) fn fonts(ui: &mut Ui, s: &mut Settings, d: &Settings, page: FontPage<'_>) -> Option<FontRequest> {
    let mut add: Option<Option<Area>> = None;
    let mut check_again = None;
    let files = s.fonts.files.clone();
    let can_add = !page.choosing && files.len() < fonts::MAX_FILES;
    group(ui, "Fonts", |ui| {
        let f = &mut s.fonts;
        let was_per_area = f.per_area;
        row(ui, "Fonts for", &mut f.per_area, d.fonts.per_area, |ui, v| {
            let options = [
                (false, "All text", "One font for menus, note text and headings".to_owned()),
                (true, "Each area", "Separate fonts for the interface, note text and headings".to_owned()),
            ];
            ui.horizontal(|ui| crate::widgets::segmented(ui, v, &options, false)).response
        });
        if f.per_area && !was_per_area {
            // Start from the font all text had.
            f.notes = f.interface.clone();
            f.headings = f.interface.clone();
        }
        let per_area = f.per_area;
        let mut menu = |ui: &mut Ui, label: &str, area: Area, tip: &str| {
            let mut value = area.field(f).clone();
            row(ui, label, &mut value, area.default_choice().to_owned(), |ui, v| {
                font_menu(ui, area, v, &files, can_add, &mut add).on_hover_text(tip)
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
        ui.add(egui::Label::new(RichText::new(problem).color(pal.warn)).wrap());
    }
    font_preview(ui, s);

    ui.add_space(8.0);
    ui.label(RichText::new("Font files").font(theme::bold(15.0)));
    ui.add_space(2.0);
    let mut remove = None;
    if files.is_empty() {
        ui.label(RichText::new("No font files added.").color(pal.muted));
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
                if ui.add_enabled(!page.choosing, egui::Button::new("Check again")).on_hover_text("Check the file and use it again").clicked() {
                    check_again = Some(path.clone());
                }
            } else if !used.is_empty() {
                ui.label(RichText::new(used.join(", ")).color(pal.muted));
            }
        });
    }
    if let Some(path) = remove {
        fonts::remove_file(&mut s.fonts, &path);
    }
    let label = if page.choosing { "Choosing a font file\u{2026}" } else { "Add font file\u{2026}" };
    if ui
        .add_enabled(can_add, egui::Button::new(label))
        .on_hover_text("Use a font file that isn't in the lists above")
        .on_disabled_hover_text(if page.choosing { "The file chooser is open" } else { "Remove a font file to add another" })
        .clicked()
    {
        add = Some(None);
    }
    ui.add(
        egui::Label::new(
            RichText::new(format!(
                "TrueType and OpenType fonts and collections (.ttf, .otf, .ttc) up to {} MB. Magnetite checks the file by drawing \
                 every character once, then reads it where it is, without copying it, and looks beside it for its bold face.",
                fonts::MAX_FILE_BYTES / (1024 * 1024)
            ))
            .small()
            .color(pal.muted),
        )
        .wrap(),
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
        .width(230.0)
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
    ui.add_space(8.0);
    ui.label(RichText::new("Preview").font(theme::bold(15.0)));
    ui.add_space(2.0);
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
    ui.label(RichText::new("The note text size is under Notes.").small().color(v.weak_text_color()));
}

/// The Calendar page: layout, the time grid and new-event defaults.
pub(super) fn calendar(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Layout", |ui| {
        row(ui, "Open in", &mut s.calendar_view, d.calendar_view, |ui, v| choice(ui, v, &CalendarView::ALL, CalendarView::label));
        row(ui, "Week starts on", &mut s.week_starts_monday, d.week_starts_monday, |ui, v| {
            choice(ui, v, &[true, false], |monday| if monday { "Monday" } else { "Sunday" })
        });
        row(ui, "Weekends in Week view", &mut s.calendar_weekends, d.calendar_weekends, |ui, v| {
            let text = if *v { "Shown" } else { "Hidden (Monday to Friday)" };
            ui.checkbox(v, text)
        });
    });
    group(ui, "Day and Week grid", |ui| {
        row(ui, "Scroll to", &mut s.calendar_day_start, d.calendar_day_start, |ui, v| {
            ui.add(
                egui::DragValue::new(v)
                    .range(0..=23)
                    .speed(0.1)
                    .clamp_existing_to_range(false)
                    .custom_formatter(|h, _| crate::widgets::friendly_time(chrono::NaiveTime::from_hms_opt(h as u32 % 24, 0, 0).unwrap_or_default())),
            )
            .on_hover_text("The hour the Day and Week views show first")
        });
        row(ui, "Hour height", &mut s.calendar_hour_height, d.calendar_hour_height, |ui, v| {
            ui.add(egui::Slider::new(v, CALENDAR_HOUR_HEIGHT).clamping(egui::SliderClamping::Edits).step_by(4.0).suffix(" pt"))
                .on_hover_text("Taller hours fit more text; shorter hours fit more of the day")
        });
    });
    group(ui, "New events", |ui| {
        row(ui, "Length", &mut s.calendar_event_minutes, d.calendar_event_minutes, |ui, v| {
            choice(ui, v, &[15, 30, 45, 50, 60, 75, 90, 120], |m| match m {
                15 => "15 minutes",
                30 => "30 minutes",
                45 => "45 minutes",
                50 => "50 minutes",
                60 => "1 hour",
                75 => "1 hour 15 minutes",
                90 => "1 hour 30 minutes",
                120 => "2 hours",
                _ => "Custom",
            })
        });
        row(ui, "Alert", &mut s.calendar_alert_min, d.calendar_alert_min, |ui, v| {
            let mut choices: Vec<Option<u32>> = vec![None];
            choices.extend(crate::events::ALERT_CHOICES.iter().map(|m| Some(*m)));
            egui::ComboBox::from_id_salt("settings.calendar_alert")
                .selected_text(crate::events::alert_label(*v))
                .show_ui(ui, |ui| {
                    for c in choices {
                        ui.selectable_value(v, c, crate::events::alert_label(c));
                    }
                })
                .response
        });
    });
    ui.label(
        RichText::new("Alerts use your desktop notification settings (Settings \u{203a} Focus). Subscribed calendars never alert.")
            .small()
            .color(ui.visuals().weak_text_color()),
    );
}

pub(super) fn tasks(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Task lists", |ui| {
        row(ui, "Open on startup", &mut s.startup_list, d.startup_list, |ui, v| {
            choice(ui, v, &Smart::ALL, Smart::label)
        });
        row(ui, "Task view", &mut s.view, d.view, |ui, v| {
            choice(ui, v, &ViewMode::ALL, ViewMode::label)
        });
        row(ui, "Sort by", &mut s.sort, d.sort, |ui, v| {
            choice(ui, v, &SortBy::ALL, SortBy::label)
        });
        toggle(ui, "Compact rows", &mut s.compact_task_rows, d.compact_task_rows);
        toggle(ui, "Tags in list rows", &mut s.show_task_tags, d.show_task_tags);
        toggle(ui, "Show completed tasks", &mut s.show_completed, d.show_completed);
    });
    group(ui, "Scheduling", |ui| {
        row(
            ui,
            "Week starts on",
            &mut s.week_starts_monday,
            d.week_starts_monday,
            |ui, v| choice(ui, v, &[true, false], |monday| if monday { "Monday" } else { "Sunday" }),
        );
        row(
            ui,
            "Urgent when due within",
            &mut s.auto_urgent_days,
            d.auto_urgent_days,
            |ui, v| {
                ui.add(
                    egui::DragValue::new(v)
                        .range(0..=60)
                        .speed(0.2)
                        .clamp_existing_to_range(false)
                        .custom_formatter(|v, _| plural_days(v))
                        .custom_parser(parse_days),
                )
                .on_hover_text("The matrix treats upcoming tasks within this many days as urgent.")
            },
        );
    });
}

pub(super) fn notes(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Documents", |ui| {
        row(ui, "New notes", &mut s.note_format, d.note_format.clone(), |ui, v| {
            let current = Kind::from_id(v).filter(|k| Kind::NOTES.contains(k)).unwrap_or(Kind::Markdown);
            egui::ComboBox::from_id_salt("note_format")
                .selected_text(current.label())
                .show_ui(ui, |ui| {
                    for kind in Kind::NOTES {
                        if ui.selectable_label(kind == current, kind.label()).clicked() {
                            *v = kind.id().to_owned();
                        }
                    }
                })
                .response
                .on_hover_text(
                    "The format of new notes, notes made from links and, in Markdown or plain text, daily notes \
                     and templates. Any other kind is a click away in the + menu.",
                )
        });
        row(ui, "Markdown in plain text", &mut s.markdown_in_text, d.markdown_in_text, |ui, v| {
            let text = if *v { "On" } else { "Off" };
            ui.checkbox(v, text).on_hover_text(
                "Edit .txt files with the Markdown tools, styling, outline and reading view. The files stay plain text.",
            )
        });
    });
    group(ui, "Note editor", |ui| {
        row(ui, "Editing", &mut s.editor_markdown, d.editor_markdown, |ui, v| {
            choice(ui, v, &[false, true], |markdown| if markdown { "Markdown source" } else { "Formatted" })
                .on_hover_text("Formatted: notes look as they read while you type, like a word processor.\nMarkdown source: edit the plain Markdown with its symbols.\nThe file is the same either way.")
        });
        row(ui, "Font size", &mut s.editor_font_size, d.editor_font_size, |ui, v| {
            number(ui, v, 8.0..=40.0, " pt", 0.2)
        });
        row(
            ui,
            "Text column width",
            &mut s.editor_max_width,
            d.editor_max_width,
            |ui, v| number(ui, v, 300.0..=4000.0, " pt", 2.0),
        );
        toggle(ui, "Notebook paper", &mut s.editor_notebook_paper, d.editor_notebook_paper);
        toggle(
            ui,
            "Formatting toolbar",
            &mut s.editor_show_toolbar,
            d.editor_show_toolbar,
        );
        toggle(ui, "Heading outline", &mut s.editor_show_outline, d.editor_show_outline);
        toggle(
            ui,
            "Word count",
            &mut s.editor_show_word_count,
            d.editor_show_word_count,
        );
        toggle(
            ui,
            "Continue lists on Enter",
            &mut s.editor_continue_lists,
            d.editor_continue_lists,
        );
    });
    images(ui, s, d);
    group(ui, "Links", |ui| {
        toggle(ui, "Suggest notes after [[", &mut s.link_suggestions, d.link_suggestions);
        ui.add_enabled_ui(s.link_suggestions, |ui| {
            row(ui, "Suggestions shown", &mut s.link_suggestion_rows, d.link_suggestion_rows, |ui, v| {
                number(ui, v, 3..=15, "", 0.05)
            });
        });
        toggle(ui, "Update links when notes move", &mut s.link_auto_update, d.link_auto_update);
        toggle(ui, "Show linked notes", &mut s.editor_show_backlinks, d.editor_show_backlinks);
    });
    toolbar_tools(ui, s, d);
}

/// Where images dropped on a note are kept, and how notes show them.
fn images(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Images", |ui| {
        row(ui, "Keep dropped images in", &mut s.image_storage, d.image_storage, |ui, v| {
            choice(ui, v, &ImageStorage::ALL, ImageStorage::label).on_hover_text(match *v {
                ImageStorage::NoteFolder => "A copy goes in a folder beside the note, named after it (Lecture.assets). It moves and is renamed with the note.",
                ImageStorage::SharedFolder => "A copy goes in one folder inside your notes folder, used by every note.",
                ImageStorage::LinkOriginal => "No copy is made: the note links to the file where it is. If the file moves, the note offers to find it again.",
            })
        });
        if s.image_storage == ImageStorage::SharedFolder {
            row(ui, "Shared folder", &mut s.image_folder, d.image_folder.clone(), |ui, v| {
                ui.add(egui::TextEdit::singleline(v).desired_width(180.0).hint_text(crate::model::DEFAULT_IMAGE_FOLDER))
                    .on_hover_text("A folder inside your notes folder. It is hidden from the notes list while it holds only images.")
            });
        }
        row(ui, "Show images", &mut s.image_display, d.image_display, |ui, v| {
            choice(ui, v, &ImageDisplay::ALL, ImageDisplay::label).on_hover_text("Links stay ordinary Markdown either way, so other apps can show the images too.")
        });
        row(ui, "Widest image", &mut s.image_width, d.image_width, |ui, v| {
            number(ui, v, IMAGE_WIDTH_PCT, "% of the text", 0.5)
                .on_hover_text("Pictures are never shown larger than they are. A size picked for one image (right-click it) wins.")
        });
        row(ui, "Tallest image", &mut s.image_max_height, d.image_max_height, |ui, v| {
            number(ui, v, IMAGE_MAX_HEIGHT, " pt", 2.0)
        });
    });
}

/// Which formatting tools the toolbar shows for each kind of document, and
/// in which order. Chosen tools come first; tools that don't fit the window
/// move into its + menu.
fn toolbar_tools(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    ui.add_space(8.0);
    ui.label(RichText::new("Toolbar tools").font(theme::bold(15.0)));
    ui.label(
        RichText::new("Each kind of document has the tools of its own syntax. Tools that don't fit the window move into the toolbar's + menu.")
            .small()
            .color(ui.visuals().weak_text_color()),
    );
    ui.add_space(6.0);
    let id = egui::Id::new("settings.toolbar_kind");
    let mut kind = ui.data(|m| m.get_temp::<Kind>(id)).unwrap_or(Kind::Markdown);
    let options: Vec<(Kind, &str, String)> =
        Kind::ALL.iter().map(|k| (*k, k.label(), format!("The toolbar of {} documents", k.label()))).collect();
    if crate::widgets::segmented(ui, &mut kind, &options, false) {
        ui.data_mut(|m| m.insert_temp(id, kind));
    }
    ui.add_space(6.0);
    if kind == Kind::Text && s.markdown_in_text {
        ui.label(
            RichText::new("Plain text files use the Markdown tools while Markdown in plain text is on.")
                .small()
                .color(ui.visuals().weak_text_color()),
        );
        ui.add_space(4.0);
    }
    let chosen = customize::toolbar(s, kind);
    let mut rows: Vec<(Tool, bool)> = chosen.iter().map(|t| (*t, true)).collect();
    rows.extend(kind.tools().iter().filter(|t| !chosen.contains(t)).map(|t| (*t, false)));
    let example = kind.example();
    let paint = |ui: &Ui, c: egui::Pos2, tool: Tool, color: egui::Color32| crate::notes::editor::paint_tool_icon(ui, c, tool, example, color);
    let label = |tool: Tool| example.tool_label(tool);
    if let Some(edit) = order_list(ui, kind.id(), &rows, chosen.len(), label, paint) {
        apply_edit(&mut rows, edit);
        // A newly chosen tool joins the end of the chosen ones; an unchosen one leaves them.
        let mut tools: Vec<Tool> = rows.iter().filter(|(_, on)| *on).map(|(t, _)| *t).collect();
        if let ListEdit::Toggle(i) = edit {
            let tool = rows[i].0;
            tools.retain(|t| *t != tool);
            if rows[i].1 {
                let pos = chosen.len().min(tools.len());
                tools.insert(pos, tool);
            }
        }
        let ids: Vec<String> = tools.iter().map(|t| t.id().to_owned()).collect();
        if kind == Kind::Markdown {
            s.note_toolbar = ids;
        } else if tools == kind.default_tools() {
            s.format_toolbars.remove(kind.id());
        } else {
            s.format_toolbars.insert(kind.id().to_owned(), ids);
        }
    }
    let changed = customize::toolbar(s, kind) != customize::toolbar(d, kind);
    if ui.add_enabled(changed, egui::Button::new(format!("Restore the {} tools", kind.label()))).clicked() {
        if kind == Kind::Markdown {
            s.note_toolbar.clone_from(&d.note_toolbar);
        } else {
            s.format_toolbars.remove(kind.id());
        }
    }
}

/// The Sidebar page: which sections exist, and what each sidebar shows.
pub(super) fn sidebar(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Sections", |ui| {
        // One section always stays on, so the window is never empty.
        let on = [s.tasks_section, s.calendar_section, s.notes_section].iter().filter(|v| **v).count();
        let (only_tasks, only_calendar, only_notes) = (on == 1 && s.tasks_section, on == 1 && s.calendar_section, on == 1 && s.notes_section);
        row(ui, "Tasks", &mut s.tasks_section, d.tasks_section, |ui, v| {
            let text = if *v { "On" } else { "Off" };
            ui.add_enabled(!only_tasks, egui::Checkbox::new(v, text)).on_disabled_hover_text("Keep at least one section")
        });
        row(ui, "Calendar", &mut s.calendar_section, d.calendar_section, |ui, v| {
            let text = if *v { "On" } else { "Off" };
            ui.add_enabled(!only_calendar, egui::Checkbox::new(v, text)).on_disabled_hover_text("Keep at least one section")
        });
        row(ui, "Notes", &mut s.notes_section, d.notes_section, |ui, v| {
            let text = if *v { "On" } else { "Off" };
            ui.add_enabled(!only_notes, egui::Checkbox::new(v, text)).on_disabled_hover_text("Keep at least one section")
        });
    });
    ui.label(
        RichText::new("Turning a section off hides it and keeps everything in it. Task reminders pause while Tasks is off; event alerts and calendar updates pause while Calendar is off.")
            .small()
            .color(ui.visuals().weak_text_color()),
    );
    layout_group::<TaskNav>(ui, "Tasks sidebar", &mut s.task_sidebar, &d.task_sidebar, |i| i.icon());
    layout_group::<NoteNav>(ui, "Notes sidebar", &mut s.note_sidebar, &d.note_sidebar, |i| i.icon());
}

fn layout_group<T: LayoutItem>(ui: &mut Ui, title: &str, layout: &mut SidebarLayout, default: &SidebarLayout, icon: fn(T) -> Icon) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).font(theme::bold(15.0)));
    ui.add_space(4.0);
    let mut rows = layout.items::<T>();
    let paint = |ui: &Ui, c: egui::Pos2, item: T, color: egui::Color32| icons::paint(ui.painter(), c, icon(item), color);
    let len = rows.len();
    if let Some(edit) = order_list(ui, title, &rows, len, |item: T| item.label(), paint) {
        apply_edit(&mut rows, edit);
        *layout = SidebarLayout::from_items(&rows);
    }
    if ui.add_enabled(layout != default, egui::Button::new(format!("Restore the {}", title.to_lowercase()))).clicked() {
        *layout = default.clone();
    }
}

/// A change made in an [`order_list`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListEdit {
    Toggle(usize),
    /// Swap with the row above.
    Up(usize),
    Down(usize),
}

fn apply_edit<T>(rows: &mut [(T, bool)], edit: ListEdit) {
    match edit {
        ListEdit::Toggle(i) => rows[i].1 = !rows[i].1,
        ListEdit::Up(i) => rows.swap(i - 1, i),
        ListEdit::Down(i) => rows.swap(i, i + 1),
    }
}

/// Rows with a checkbox, an icon and a name. The first `movable` rows can be
/// moved up and down among themselves. Returns the change the user made.
fn order_list<T: LayoutItem>(
    ui: &mut Ui,
    salt: &str,
    rows: &[(T, bool)],
    movable: usize,
    name_of: impl Fn(T) -> &'static str,
    paint: impl Fn(&Ui, egui::Pos2, T, egui::Color32),
) -> Option<ListEdit> {
    let mut edit = None;
    let width = ui.available_width().min(380.0);
    ui.push_id(salt, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for (i, (item, shown)) in rows.iter().enumerate() {
            ui.allocate_ui_with_layout(egui::vec2(width, 28.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_size(egui::vec2(width, 28.0));
                let mut on = *shown;
                let check = ui.checkbox(&mut on, "").on_hover_text(if *shown { "Shown" } else { "Hidden" });
                let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                let color = if *shown { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
                paint(ui, rect.center(), *item, color);
                let name = RichText::new(name_of(*item)).color(color);
                let label = ui.add(egui::Label::new(name).sense(egui::Sense::click()));
                let check = check.labelled_by(label.id);
                if check.changed() || label.clicked() {
                    edit = Some(ListEdit::Toggle(i));
                }
                if i < movable {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let muted = ui.visuals().weak_text_color();
                        let down = ui.add_enabled_ui(i + 1 < movable, |ui| icons::small_button(ui, Icon::ArrowDown, muted, &format!("Move {} down", name_of(*item)))).inner;
                        let up = ui.add_enabled_ui(i > 0, |ui| icons::small_button(ui, Icon::ArrowUp, muted, &format!("Move {} up", name_of(*item)))).inner;
                        if down.clicked() {
                            edit = Some(ListEdit::Down(i));
                        }
                        if up.clicked() {
                            edit = Some(ListEdit::Up(i));
                        }
                    });
                }
            });
        }
    });
    ui.add_space(4.0);
    edit
}

pub(super) fn focus(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Focus timer", |ui| {
        row(
            ui,
            "Focus session",
            &mut s.pomodoro_work_min,
            d.pomodoro_work_min,
            |ui, v| number(ui, v, 1..=180, " min", 0.2),
        );
        row(
            ui,
            "Short break",
            &mut s.pomodoro_short_break_min,
            d.pomodoro_short_break_min,
            |ui, v| number(ui, v, 1..=60, " min", 0.2),
        );
        row(
            ui,
            "Long break",
            &mut s.pomodoro_long_break_min,
            d.pomodoro_long_break_min,
            |ui, v| number(ui, v, 1..=120, " min", 0.2),
        );
        row(
            ui,
            "Long break every",
            &mut s.pomodoro_long_every,
            d.pomodoro_long_every,
            |ui, v| number(ui, v, 1..=12, " sessions", 0.1),
        );
        toggle(
            ui,
            "Start breaks automatically",
            &mut s.pomodoro_auto_start_breaks,
            d.pomodoro_auto_start_breaks,
        );
        toggle(
            ui,
            "Start next focus automatically",
            &mut s.pomodoro_auto_start_focus,
            d.pomodoro_auto_start_focus,
        );
    });
    group(ui, "Reminders", |ui| {
        row(
            ui,
            "Timed task reminder",
            &mut s.default_reminder_min,
            d.default_reminder_min,
            |ui, v| {
                egui::ComboBox::from_id_salt("default_reminder")
                    .selected_text(reminder_label(*v))
                    .show_ui(ui, |ui| {
                        ui.selectable_value(v, None, "None");
                        for m in REMINDER_CHOICES {
                            ui.selectable_value(v, Some(m), reminder_label(Some(m)));
                        }
                    })
                    .response
                    .on_hover_text("Applies to new timed tasks created with quick add.")
            },
        );
        row(
            ui,
            "Snooze duration",
            &mut s.reminder_snooze_min,
            d.reminder_snooze_min,
            |ui, v| number(ui, v, 1..=MAX_REMINDER_SNOOZE_MIN, " min", 0.25),
        );
        toggle(ui, "Desktop notifications", &mut s.notifications, d.notifications);
    });
}

pub(super) fn advanced(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Saving and storage", |ui| {
        row(
            ui,
            "Note autosave delay",
            &mut s.autosave_secs,
            d.autosave_secs,
            |ui, v| number(ui, v, 0.2..=60.0, " s", 0.1)
                .on_hover_text("Save the open note after this pause in typing."),
        );
        row(
            ui,
            "Archive completed after",
            &mut s.auto_archive_days,
            d.auto_archive_days,
            |ui, v| {
                ui.add(
                    egui::DragValue::new(v)
                        .range(0..=365)
                        .clamp_existing_to_range(false)
                        .speed(0.25)
                        .custom_formatter(|n, _| if n < 0.5 { "Never".into() } else { plural_days(n) })
                        .custom_parser(parse_days),
                )
                .on_hover_text("Applied at startup. Enter 0 to disable. The 200 most recently archived tasks can be restored below; older ones stay in archive.jsonl.")
            },
        );
    });
}
