//! The General, Appearance and Layout pages.

use eframe::egui::{self, Color32, Response, Ui};

use super::controls::{
    action_row, apply_edit, button, card, choice, group, group_title, menu, notice, order_list, row, row_note, rows_card, slider,
    switch_row, switch_row_if, wide_row, Jump,
};
use super::SettingsTab;
use crate::customize::{LayoutItem, NoteNav, SidebarLayout, TaskNav};
use crate::icons::{self, Icon};
use crate::model::{Settings, StartSection, ThemeChoice, TOAST_SECS, TOOLTIP_DELAY_MS};
use crate::theme::{self, Density, Theme, Token, THEMES};

pub(super) fn general(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Startup", |ui| {
        let help = "The section shown when Magnetite opens. Sections that are off are skipped.";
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
        let help = "The calendar's first column, the date pickers and the board's \u{201c}this week\u{201d}.";
        row(ui, "Week starts on", Some(help), &mut s.week_starts_monday, d.week_starts_monday, |ui, v| {
            menu(ui, v, &[(true, "Monday", ""), (false, "Sunday", "")])
        });
        row(ui, "Clock", Some("How times are shown and typed everywhere."), &mut s.clock_24h, d.clock_24h, |ui, v| {
            menu(ui, v, &[(false, "12-hour (3:30pm)", ""), (true, "24-hour (15:30)", "")])
        });
    });
    group(ui, "Behaviour", |ui| {
        let help = "Short explanations when the pointer rests on a button.";
        switch_row(ui, "Tool tips", Some(help), &mut s.tool_tips, d.tool_tips);
        let tips = s.tool_tips;
        row(ui, "Hover delay", Some("How long to wait before a tool tip appears."), &mut s.tooltip_delay_ms, d.tooltip_delay_ms, |ui, v| {
            ui.add_enabled_ui(tips, |ui| super::controls::number(ui, v, TOOLTIP_DELAY_MS, " ms", 10.0))
                .inner
                .on_disabled_hover_text("Turn on tool tips first")
        });
        let help = "How long messages such as \u{201c}Task deleted\u{201d} stay. Errors stay twice as long.";
        row(ui, "Messages stay for", Some(help), &mut s.toast_secs, d.toast_secs, |ui, v| {
            super::controls::number(ui, v, TOAST_SECS, " s", 0.05)
        });
        let help = "Menus, panels and scrolling change at once instead of sliding.";
        switch_row(ui, "Reduce motion", Some(help), &mut s.reduce_motion, d.reduce_motion);
    });
}

/// `integrated_now`: the open window uses the integrated title bar.
pub(super) fn appearance(ui: &mut Ui, s: &mut Settings, d: &Settings, integrated_now: bool) {
    // The theme the window shows right now is the one the colours edit.
    let dark_now = ui.visuals().dark_mode;
    group(ui, "Theme", |ui| {
        let help = "System follows your computer\u{2019}s light or dark mode.";
        row(ui, "Mode", Some(help), &mut s.theme, d.theme, |ui, v| {
            menu(ui, v, &[(ThemeChoice::System, "Match system", ""), (ThemeChoice::Light, "Light", ""), (ThemeChoice::Dark, "Dark", "")])
        });
        for dark in [false, true] {
            let (label, help) = if dark {
                ("Dark theme", "Used while Magnetite is dark.")
            } else {
                ("Light theme", "Used while Magnetite is light.")
            };
            let chosen = theme::chosen(s, dark).id;
            let default = if dark { theme::DEFAULT_DARK } else { theme::DEFAULT_LIGHT };
            let (reset, picked) = wide_row(ui, label, Some(help), chosen != default, |ui| gallery(ui, s, dark));
            let pick = if reset { Some(default) } else { picked };
            if let Some(id) = pick {
                if dark {
                    id.clone_into(&mut s.dark_theme);
                } else {
                    id.clone_into(&mut s.light_theme);
                }
                // Picking a theme of the other kind shows it.
                if s.theme != ThemeChoice::System {
                    s.theme = if dark { ThemeChoice::Dark } else { ThemeChoice::Light };
                }
            }
        }
    });
    colours(ui, s, dark_now);
    group(ui, "Interface", |ui| {
        let help = "How much room buttons, rows and menus get.";
        row(ui, "Density", Some(help), &mut s.density, d.density.clone(), |ui, v| {
            let shown = Density::from_id(v);
            let mut density = shown;
            let response = choice(ui, &mut density, &Density::ALL, Density::label);
            if density != shown {
                *v = density.id().to_owned();
            }
            response
        });
        row(ui, "Corners", Some("How round buttons, cards and lists are."), &mut s.corner_radius, d.corner_radius, |ui, v| {
            slider(ui, v, theme::CORNERS, " pt", 1.0)
        });
        let help = "Makes everything bigger or smaller. The zoom keys change it too.";
        row(ui, "Zoom", Some(help), &mut s.zoom, d.zoom, super::zoom_slider);
        row(ui, "Sidebar width", Some("You can also drag the sidebar\u{2019}s edge."), &mut s.sidebar_width, d.sidebar_width, |ui, v| {
            slider(ui, v, 160.0..=420.0, " pt", 1.0)
        });
    });
    group(ui, "Window", |ui| {
        let help = "Your system\u{2019}s title bar instead of Magnetite\u{2019}s own.";
        switch_row(ui, "Standard title bar", Some(help), &mut s.standard_title_bar, d.standard_title_bar);
        if s.standard_title_bar == integrated_now {
            row_note(ui, "Applies when you reopen Magnetite.");
        }
    });
}

/// Width of a theme's card in the gallery.
const THEME_CARD_W: f32 = 132.0;

/// The light or dark themes as cards with a preview. Returns the id of the
/// one clicked.
fn gallery(ui: &mut Ui, s: &Settings, dark: bool) -> Option<&'static str> {
    let chosen = theme::chosen(s, dark).id;
    let corners = s.corners();
    let mut picked = None;
    let themes: Vec<&Theme> = THEMES.iter().filter(|t| t.dark == dark).collect();
    let gap = 10.0;
    let per_line = (((ui.available_width() + gap) / (THEME_CARD_W + gap)).floor() as usize).max(1);
    let width = ((ui.available_width() + gap) / per_line as f32 - gap).max(80.0);
    for line in themes.chunks(per_line) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for t in line {
                if theme_card(ui, t, &theme::resolve(s, t), t.id == chosen, width, corners).clicked() {
                    picked = Some(t.id);
                }
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.y);
    }
    picked
}

/// One theme in the gallery: its preview and name, ringed in the accent
/// colour while chosen.
fn theme_card(ui: &mut Ui, t: &Theme, colors: &theme::Colors, chosen: bool, width: f32, corners: f32) -> Response {
    let preview_h = (width * 0.56).round();
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, preview_h + 24.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), chosen, t.name));
    if ui.is_rect_visible(rect) {
        let preview = egui::Rect::from_min_size(rect.min, egui::vec2(width, preview_h));
        theme::paint_preview(ui.painter(), preview, colors, corners.min(8.0));
        let accent = ui.visuals().hyperlink_color;
        if chosen {
            ui.painter().rect_stroke(preview.expand(2.5), corners.min(8.0) + 2.5, egui::Stroke::new(2.0, accent), egui::StrokeKind::Inside);
        } else if response.hovered() || response.has_focus() {
            let hover = ui.visuals().widgets.hovered.bg_stroke.color;
            ui.painter().rect_stroke(preview.expand(2.5), corners.min(8.0) + 2.5, egui::Stroke::new(1.5, hover), egui::StrokeKind::Inside);
        }
        let color = if chosen { ui.visuals().strong_text_color() } else { ui.visuals().text_color() };
        // One line, so every row of cards lines up; the tool tip has the whole name.
        let mut job = egui::text::LayoutJob::single_section(t.name.to_owned(), egui::TextFormat::simple(egui::FontId::proportional(12.0), color));
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        let name = ui.painter().layout_job(job);
        let at = egui::pos2(rect.left() + 1.0, preview.bottom() + 6.0);
        ui.painter().galley(at, name, color);
    }
    let tip = if t.credit.is_empty() { t.name.to_owned() } else { format!("{}, from the {} palette", t.name, t.credit) };
    response.on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Id of the switch that shows every colour of the theme (temp memory).
pub(super) const ADVANCED_ID: &str = "settings.theme.advanced";
/// The colours text pasted to import, until it reads as colours.
const IMPORT_ID: &str = "settings.theme.import";

/// The accent and, under Advanced, every colour of the theme the window
/// shows, saved as changes to that theme.
fn colours(ui: &mut Ui, s: &mut Settings, dark: bool) {
    let t = theme::chosen(s, dark);
    let base = base_colors(s, t);
    let mut now = theme::resolve(s, t);
    group_title(ui, "Colours", Some(&format!("Changes apply to {}, the theme shown now.", t.name)));
    rows_card(ui, |ui| {
        let changed = now.accent != t.colors.accent;
        let help = "The current item, switches, links and main buttons.";
        let (reset, swatch) = wide_row(ui, "Accent colour", Some(help), changed, |ui| accent_swatches(ui, t, now.accent));
        if reset {
            set_colour(s, t, &base, Token::Accent, t.colors.accent);
        } else if let Some(c) = swatch {
            set_colour(s, t, &base, Token::Accent, c);
        }
        let advanced_id = egui::Id::new(ADVANCED_ID);
        let mut advanced = ui.data(|d| d.get_temp::<bool>(advanced_id)).unwrap_or(false);
        let label = "Advanced colours";
        let help = "Every colour of this theme, one by one, and a way to copy or paste them all.";
        action_row(ui, label, Some(help), |ui| {
            let response = button(ui, if advanced { "Hide" } else { "Show" });
            if response.clicked() {
                advanced = !advanced;
                ui.data_mut(|d| d.insert_temp(advanced_id, advanced));
            }
            response
        });
        if advanced {
            for token in Token::ALL.into_iter().filter(|t| *t != Token::Accent) {
                let mut value = token.get(&now);
                let default = token.get(&base);
                row(ui, token.name(), Some(token.about()), &mut value, default, |ui, v| colour_edit(ui, (t.id, token), v));
                if value != token.get(&now) {
                    set_colour(s, t, &base, token, value);
                    token.set(&mut now, value);
                }
            }
            let mut copy = false;
            action_row(ui, "Share colours", Some("Copy them as text, or paste text copied from another theme."), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let response = button(ui, "Copy").on_hover_text("Copy this theme\u{2019}s colours as text");
                copy = response.clicked();
                import_field(ui, s, t, &base);
                response
            });
            if copy {
                ui.ctx().copy_text(export(&now));
            }
            let edited = s.theme_colors.get(t.id).is_some_and(|m| !m.is_empty());
            action_row(ui, "Reset colours", Some("Put every colour of this theme back as it comes."), |ui| {
                let response = ui.add_enabled_ui(edited, |ui| button(ui, "Reset")).inner.on_disabled_hover_text("No colour of this theme is changed");
                if response.clicked() {
                    s.theme_colors.remove(t.id);
                    s.accent = theme::LEGACY_ACCENT;
                }
                response
            });
        }
    });
    if !t.credit.is_empty() {
        notice(ui, &format!("{} uses the colours of {}.", t.name, t.credit));
    }
}

/// `t`'s colours before any change made to it here (a colour chosen before
/// themes still counts as its accent).
fn base_colors(s: &Settings, t: &Theme) -> theme::Colors {
    let plain = Settings { theme_colors: Default::default(), ..s.clone() };
    theme::resolve(&plain, t)
}

/// Save `token` of theme `t` as `value`, or forget the change when it is
/// the theme's own colour again.
fn set_colour(s: &mut Settings, t: &Theme, base: &theme::Colors, token: Token, value: Color32) {
    if token == Token::Accent {
        // An accent chosen before themes applied to all of them and would
        // win over this one: from now on each theme keeps its own.
        s.accent = theme::LEGACY_ACCENT;
    }
    let own = if token == Token::Accent { t.colors.accent } else { token.get(base) };
    let changes = s.theme_colors.entry(t.id.to_owned()).or_default();
    if value == own {
        changes.remove(token.id());
    } else {
        changes.insert(token.id().to_owned(), theme::to_hex(value));
    }
    if changes.is_empty() {
        s.theme_colors.remove(t.id);
    }
}

/// The theme's named accents as swatches, and a picker for any other.
/// Returns the colour picked.
fn accent_swatches(ui: &mut Ui, t: &Theme, current: Color32) -> Option<Color32> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for &(name, value) in t.accents {
            let colour = theme::parse_hex(&format!("{value:06x}")).unwrap_or(current);
            let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
            let selected = colour == current;
            if ui.is_rect_visible(rect) {
                let c = rect.center();
                ui.painter().circle_filled(c, 8.5, colour);
                if selected {
                    ui.painter().circle_stroke(c, 10.5, egui::Stroke::new(1.5, ui.visuals().strong_text_color()));
                } else if response.hovered() {
                    ui.painter().circle_stroke(c, 10.5, egui::Stroke::new(1.0, ui.visuals().weak_text_color()));
                }
            }
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, name));
            if response.on_hover_text(name).clicked() {
                picked = Some(colour);
            }
        }
        ui.add_space(4.0);
        let mut rgb = [current.r(), current.g(), current.b()];
        if egui::widgets::color_picker::color_edit_button_srgb(ui, &mut rgb).on_hover_text("Any other colour").changed() {
            picked = Some(Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        }
    });
    picked
}

/// A colour: a swatch that opens a picker, and its hex code to type.
fn colour_edit(ui: &mut Ui, key: (&str, Token), value: &mut Color32) -> Response {
    let id = egui::Id::new(("settings.theme.hex", key.0, key.1.id()));
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_else(|| theme::to_hex(*value));
    let field = ui.add(
        egui::TextEdit::singleline(&mut text)
            .id(id)
            .desired_width(78.0)
            .char_limit(7)
            .margin(egui::Margin::symmetric(8, 5))
            .font(egui::TextStyle::Monospace),
    );
    let mut response = field.clone();
    if field.has_focus() {
        if let Some(c) = theme::parse_hex(&text).filter(|c| c != value) {
            *value = c;
            response.mark_changed();
        }
        ui.data_mut(|d| d.insert_temp(id, text));
    } else if ui.data(|d| d.get_temp::<String>(id).is_some()) {
        ui.data_mut(|d| d.remove::<String>(id));
    }
    let mut rgb = [value.r(), value.g(), value.b()];
    // The swatch takes what the field leaves of the control column.
    let room = ui.available_width();
    if room.is_finite() {
        ui.spacing_mut().interact_size.x = room.max(24.0);
    }
    if egui::widgets::color_picker::color_edit_button_srgb(ui, &mut rgb).changed() {
        *value = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
        response.mark_changed();
    }
    response
}

/// The colours as text, one `"id": "#rrggbb"` pair each.
fn export(c: &theme::Colors) -> String {
    let pairs: Vec<String> = Token::ALL.iter().map(|t| format!("\"{}\": \"{}\"", t.id(), theme::to_hex(t.get(c)))).collect();
    format!("{{{}}}", pairs.join(", "))
}

/// Colours in text made by [`export`] (or by hand): those it names and can
/// read. Anything else in it is ignored.
fn import(text: &str) -> Vec<(Token, Color32)> {
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(text.trim()) else { return Vec::new() };
    map.iter()
        .filter_map(|(k, v)| Some((Token::from_id(k)?, theme::parse_hex(v.as_str()?)?)))
        .collect()
}

/// A field to paste colours into; they apply as soon as they read as colours.
fn import_field(ui: &mut Ui, s: &mut Settings, t: &Theme, base: &theme::Colors) {
    let id = egui::Id::new(IMPORT_ID);
    let mut text = ui.data(|d| d.get_temp::<String>(id)).unwrap_or_default();
    let field = ui.add(
        egui::TextEdit::singleline(&mut text)
            .desired_width(110.0)
            .char_limit(1000)
            .margin(egui::Margin::symmetric(8, 5))
            .hint_text("Paste colours"),
    );
    let colours = import(&text);
    if colours.is_empty() {
        if field.changed() {
            ui.data_mut(|d| d.insert_temp(id, text));
        }
    } else {
        for (token, value) in colours {
            set_colour(s, t, base, token, value);
        }
        ui.data_mut(|d| d.remove::<String>(id));
    }
}

/// The Layout page: which sections and top bar parts show, and the sidebars.
pub(super) fn layout(ui: &mut Ui, s: &mut Settings, d: &Settings, jump: &mut Jump) {
    group(ui, "Sections", |ui| {
        // One section always stays on, so the window is never empty.
        let on = [s.tasks_section, s.calendar_section, s.notes_section].iter().filter(|v| **v).count();
        let keep = |this: bool| (on == 1 && this).then_some("Keep at least one section on");
        let (t, c, n) = (keep(s.tasks_section), keep(s.calendar_section), keep(s.notes_section));
        let help = "Off hides it and keeps your tasks. Reminders wait until it is back.";
        switch_row_if(ui, "Tasks", Some(help), &mut s.tasks_section, d.tasks_section, t);
        let help = "Off hides it and keeps your events. Alerts wait until it is back.";
        switch_row_if(ui, "Calendar", Some(help), &mut s.calendar_section, d.calendar_section, c);
        switch_row_if(ui, "Notes", Some("Off hides it and keeps your notes."), &mut s.notes_section, d.notes_section, n);
    });
    group(ui, "Top bar", |ui| {
        let help = "The search field. Its keys still open the command palette.";
        switch_row(ui, "Search", Some(help), &mut s.top_bar.search, d.top_bar.search);
        let help = "Off turns the timer off everywhere and stops a running session.";
        switch_row(ui, "Focus timer", Some(help), &mut s.focus_timer, d.focus_timer);
        let help = "The check mark that turns into \u{201c}Saving\u{2026}\u{201d}. Problems still show.";
        switch_row(ui, "Save status", Some(help), &mut s.top_bar.save_status, d.top_bar.save_status);
    });
    notice(ui, "The sidebar button and Settings always stay in the top bar. Keyboard shortcuts are on the Shortcuts page.");
    layout_group::<TaskNav>(ui, "Tasks sidebar", &mut s.task_sidebar, &d.task_sidebar, |i| i.icon());
    layout_group::<NoteNav>(ui, "Notes sidebar", &mut s.note_sidebar, &d.note_sidebar, |i| i.icon());
    ui.horizontal_wrapped(|ui| {
        ui.label("Formatting tools for notes are on the");
        jump.link(ui, "Notes page", SettingsTab::Notes, Some("Toolbar tools"));
    });
}

fn layout_group<T: LayoutItem>(ui: &mut Ui, title: &str, layout: &mut SidebarLayout, default: &SidebarLayout, icon: fn(T) -> Icon) {
    group_title(ui, title, Some("Switch items off to hide them. The arrows change their order."));
    card(ui, |ui| {
        let mut rows = layout.items::<T>();
        let paint = |ui: &Ui, c: egui::Pos2, item: T, color: egui::Color32| icons::paint(ui.painter(), c, icon(item), color);
        let len = rows.len();
        if let Some(edit) = order_list(ui, title, &rows, len, |item: T| item.label(), paint) {
            apply_edit(&mut rows, edit);
            *layout = SidebarLayout::from_items(&rows);
        }
        ui.add_space(8.0);
        let restore = ui.add_enabled_ui(layout != default, |ui| button(ui, &format!("Restore the {}", title.to_lowercase()))).inner;
        if restore.on_disabled_hover_text("It has its default items and order").clicked() {
            *layout = default.clone();
        }
        super::controls::target(ui, title, ui.min_rect());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_colours_replace_an_accent_chosen_before_themes() {
        let t = theme::find(theme::DEFAULT_DARK, true).expect("the default dark theme");
        let mut s = Settings { accent: [200, 40, 40], ..Settings::default() };
        let base = base_colors(&s, t);
        assert_ne!(theme::resolve(&s, t).accent, t.colors.accent, "the old accent shows first");
        // Colours copied from the theme as it comes, accent included.
        for (token, value) in import(&export(&t.colors)) {
            set_colour(&mut s, t, &base, token, value);
        }
        assert_eq!(theme::resolve(&s, t), t.colors);
        assert!(s.theme_colors.is_empty(), "nothing differs from the theme");
        assert_eq!(s.accent, theme::LEGACY_ACCENT);
    }

    #[test]
    fn pasted_text_only_sets_known_colours() {
        let found = import(r##"{"accent": "#112233", "text": "red", "nonsense": "#ffffff", "base": 5}"##);
        assert_eq!(found, vec![(Token::Accent, Color32::from_rgb(0x11, 0x22, 0x33))]);
        assert!(import("not json").is_empty());
        assert!(import("[1, 2]").is_empty());
    }
}
