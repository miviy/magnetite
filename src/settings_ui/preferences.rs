//! Controls for the selected settings tab. Every row gets its default from
//! the same Settings instance used when creating a new profile.
use super::{hex, parse_days, plural_days, reminder_label, zoom_slider, REMINDER_CHOICES};
use crate::model::{Settings, Smart, SortBy, ThemeChoice, ViewMode, LIST_COLORS, MAX_REMINDER_SNOOZE_MIN};
use crate::theme;
use eframe::egui::{self, Response, RichText, Ui};

fn group(ui: &mut Ui, title: &str, rows: impl FnOnce(&mut Ui)) {
    ui.add_space(7.0);
    ui.label(RichText::new(title).font(theme::bold(15.0)));
    let column_width = (ui.available_width() * 0.40).min(160.0);
    egui::Grid::new(title)
        .num_columns(2)
        .min_col_width(column_width)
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

fn toggle(ui: &mut Ui, label: &str, value: &mut bool, default: bool) {
    row(ui, label, value, default, |ui, v| {
        let text = if *v { "On" } else { "Off" };
        ui.checkbox(v, text)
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

pub(super) fn general(ui: &mut Ui, s: &mut Settings, d: &Settings) {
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
        toggle(ui, "System fonts", &mut s.system_fonts, d.system_fonts);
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
    group(ui, "Note editor", |ui| {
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
