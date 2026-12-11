//! The General, Appearance and Layout pages.

use eframe::egui::{self, Response, Ui};

use super::controls::{
    action_row, apply_edit, button, card, choice, group, group_title, notice, order_list, row, row_note, segments, slider, switch_row,
    switch_row_if, Jump,
};
use super::SettingsTab;
use crate::customize::{LayoutItem, NoteNav, SidebarLayout, TaskNav};
use crate::icons::{self, Icon};
use crate::model::{Settings, StartSection, ThemeChoice, LIST_COLORS, TOAST_SECS, TOOLTIP_DELAY_MS};
use crate::theme;

/// `cheat_sheet`: the keys that open the list of shortcuts. Returns true
/// when that list was asked for.
pub(super) fn general(ui: &mut Ui, s: &mut Settings, d: &Settings, cheat_sheet: &str) -> bool {
    let mut show_shortcuts = false;
    group(ui, "Startup", |ui| {
        let help = "The section Magnetite shows when it opens. A section that is turned off is skipped.";
        row(ui, "Open on launch", Some(help), &mut s.startup_section, d.startup_section.clone(), |ui, v| {
            // An id this version doesn't know stays saved until another is picked.
            let shown = StartSection::from_id(v);
            let mut start = shown;
            let response = choice(ui, &mut start, &StartSection::ALL, StartSection::label);
            if start != shown {
                *v = start.id().to_owned();
            }
            response
        });
    });
    group(ui, "Date and time", |ui| {
        let help = "The first column of the calendar, the date pickers and the board's \u{201c}this week\u{201d}.";
        row(ui, "Week starts on", Some(help), &mut s.week_starts_monday, d.week_starts_monday, |ui, v| {
            segments(ui, v, &[(true, "Monday", ""), (false, "Sunday", "")])
        });
        row(ui, "Clock", Some("How times are shown everywhere, and typed by the note toolbar's Time tool."), &mut s.clock_24h, d.clock_24h, |ui, v| {
            segments(ui, v, &[(false, "12-hour", "3:30pm"), (true, "24-hour", "15:30")])
        });
    });
    group(ui, "Help and motion", |ui| {
        let help = "Short explanations when the pointer rests on a control, like this one.";
        switch_row(ui, "Tool tips", Some(help), &mut s.tool_tips, d.tool_tips);
        let help = "How long the pointer rests on a control before its explanation appears.";
        let tips = s.tool_tips;
        row(ui, "Hover delay", Some(help), &mut s.tooltip_delay_ms, d.tooltip_delay_ms, |ui, v| {
            ui.add_enabled_ui(tips, |ui| super::controls::number(ui, v, TOOLTIP_DELAY_MS, " ms", 10.0))
                .inner
                .on_disabled_hover_text("Turn on tool tips first")
        });
        let help = "How long messages such as \u{201c}Task deleted\u{201d} stay in the corner. Errors stay twice as long.";
        row(ui, "Messages stay for", Some(help), &mut s.toast_secs, d.toast_secs, |ui, v| {
            super::controls::number(ui, v, TOAST_SECS, " s", 0.05)
        });
        let help = "Menus, panels and jumps to another place change at once instead of sliding. Also saves a little power.";
        switch_row(ui, "Reduce motion", Some(help), &mut s.reduce_motion, d.reduce_motion);
        let tip = if cheat_sheet.is_empty() { "Show available shortcuts.".to_owned() } else { format!("Show available shortcuts ({cheat_sheet}).") };
        action_row(ui, "Keyboard shortcuts", Some("A list of every shortcut. Change them on the Shortcuts page."), |ui| {
            let response = button(ui, "Show the list").on_hover_text(tip);
            if response.clicked() {
                show_shortcuts = true;
            }
            response
        });
    });
    show_shortcuts
}

/// `integrated_now`: the open window uses the integrated title bar.
pub(super) fn appearance(ui: &mut Ui, s: &mut Settings, d: &Settings, integrated_now: bool) {
    group(ui, "Theme", |ui| {
        row(ui, "Theme", Some("System follows your computer's light or dark mode."), &mut s.theme, d.theme, |ui, v| {
            segments(ui, v, &[(ThemeChoice::System, "System", ""), (ThemeChoice::Light, "Light", ""), (ThemeChoice::Dark, "Dark", "")])
        });
        let help = "Marks the current item, switches that are on, links and selected text.";
        row(ui, "Accent colour", Some(help), &mut s.accent, d.accent, accent_picker);
    });
    group(ui, "Size", |ui| {
        let help = "Makes everything bigger or smaller. The zoom keys (\u{2318}+ and \u{2318}\u{2212}, or Ctrl) change it too.";
        row(ui, "Zoom", Some(help), &mut s.zoom, d.zoom, super::zoom_slider);
        row(ui, "Sidebar width", Some("You can also drag the sidebar's edge."), &mut s.sidebar_width, d.sidebar_width, |ui, v| {
            slider(ui, v, 160.0..=420.0, " pt", 1.0)
        });
    });
    group(ui, "Window", |ui| {
        let help = "Use your system's title bar instead of Magnetite's own. Takes effect when Magnetite opens again.";
        switch_row(ui, "Standard title bar", Some(help), &mut s.standard_title_bar, d.standard_title_bar);
        if s.standard_title_bar == integrated_now {
            row_note(ui, "Applies when you reopen Magnetite.");
        }
    });
}

/// Preset colours as swatches, and a picker for any other.
fn accent_picker(ui: &mut Ui, v: &mut [u8; 3]) -> Response {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for colour in LIST_COLORS {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
            let selected = *v == colour;
            if ui.is_rect_visible(rect) {
                let c = rect.center();
                ui.painter().circle_filled(c, 7.0, theme::rgb(colour));
                if selected {
                    ui.painter().circle_stroke(c, 8.5, egui::Stroke::new(1.5, ui.visuals().text_color()));
                } else if response.hovered() {
                    ui.painter().circle_stroke(c, 8.5, egui::Stroke::new(1.0, ui.visuals().weak_text_color()));
                }
            }
            let response = response.on_hover_text(super::hex(colour));
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, super::hex(colour)));
            if response.clicked() {
                *v = colour;
            }
        }
        ui.add_space(4.0);
        egui::widgets::color_picker::color_edit_button_srgb(ui, v).on_hover_text("Any other colour");
    })
    .response
}

/// The Layout page: which sections and top bar parts show, and the sidebars.
pub(super) fn layout(ui: &mut Ui, s: &mut Settings, d: &Settings, jump: &mut Jump) {
    group(ui, "Sections", |ui| {
        // One section always stays on, so the window is never empty.
        let on = [s.tasks_section, s.calendar_section, s.notes_section].iter().filter(|v| **v).count();
        let keep = |this: bool| (on == 1 && this).then_some("Keep at least one section on");
        let hide = "Off hides the section and keeps everything in it.";
        let (t, c, n) = (keep(s.tasks_section), keep(s.calendar_section), keep(s.notes_section));
        switch_row_if(ui, "Tasks", Some(&format!("{hide} Task reminders wait until it is back on.")), &mut s.tasks_section, d.tasks_section, t);
        let help = format!("{hide} Event alerts and calendar subscriptions wait until it is back on.");
        switch_row_if(ui, "Calendar", Some(&help), &mut s.calendar_section, d.calendar_section, c);
        switch_row_if(ui, "Notes", Some(hide), &mut s.notes_section, d.notes_section, n);
    });
    group(ui, "Top bar", |ui| {
        let help = "The search field. The command palette still opens with its keys.";
        switch_row(ui, "Search", Some(help), &mut s.top_bar.search, d.top_bar.search);
        let help = "Off turns the focus timer off everywhere: the top bar, the command palette and task menus. A running session stops.";
        switch_row(ui, "Focus timer", Some(help), &mut s.focus_timer, d.focus_timer);
        switch_row(ui, "Keyboard shortcuts button", Some("The button that lists every shortcut."), &mut s.top_bar.shortcuts, d.top_bar.shortcuts);
        let help = "The check mark that turns into \u{201c}Saving\u{2026}\u{201d}. Problems saving still show as messages.";
        switch_row(ui, "Save status", Some(help), &mut s.top_bar.save_status, d.top_bar.save_status);
    });
    notice(ui, "The sidebar button and Settings always stay in the top bar.");
    layout_group::<TaskNav>(ui, "Tasks sidebar", &mut s.task_sidebar, &d.task_sidebar, |i| i.icon());
    layout_group::<NoteNav>(ui, "Notes sidebar", &mut s.note_sidebar, &d.note_sidebar, |i| i.icon());
    ui.horizontal_wrapped(|ui| {
        ui.label("Formatting tools for notes are on the");
        jump.link(ui, "Notes page", SettingsTab::Notes, Some("Toolbar tools"));
    });
}

fn layout_group<T: LayoutItem>(ui: &mut Ui, title: &str, layout: &mut SidebarLayout, default: &SidebarLayout, icon: fn(T) -> Icon) {
    group_title(ui, title, Some("Switch items off to hide them; the arrows change their order."));
    card(ui, |ui| {
        let mut rows = layout.items::<T>();
        let paint = |ui: &Ui, c: egui::Pos2, item: T, color: egui::Color32| icons::paint(ui.painter(), c, icon(item), color);
        let len = rows.len();
        if let Some(edit) = order_list(ui, title, &rows, len, |item: T| item.label(), paint) {
            apply_edit(&mut rows, edit);
            *layout = SidebarLayout::from_items(&rows);
        }
        ui.add_space(4.0);
        let restore = ui.add_enabled_ui(layout != default, |ui| button(ui, &format!("Restore the {}", title.to_lowercase()))).inner;
        if restore.on_disabled_hover_text("It has its default items and order").clicked() {
            *layout = default.clone();
        }
        super::controls::target(ui, title, ui.min_rect());
    });
}
