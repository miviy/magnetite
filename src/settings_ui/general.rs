//! The General, Appearance and Layout pages.

use std::sync::Arc;

use eframe::egui::{self, Color32, Response, Ui};

use super::controls::{
    action_row, apply_edit, button, card, choice, group, group_title, menu, notice, order_list, row, row_note, row_warning, rows_card,
    scale_slider, slider, switch_row, switch_row_if, wide_row, Jump,
};
use super::SettingsTab;
use crate::caret::{self, Shape, Tint};
use crate::customize::{CalendarHome, HomeSection, NoteHome, TaskHome, LayoutItem, NoteNav, SidebarLayout, TaskNav};
use crate::icons::{self, Icon};
use crate::model::{Settings, SplitOpens, StartSection, ThemeChoice, SCROLL_SPEED, TOAST_SECS, TOOLTIP_DELAY_MS};
use crate::theme::{self, Density, Theme, Token, THEMES};

pub(super) fn general(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    group(ui, "Startup", |ui| {
        row(ui, "Open on launch", None, &mut s.startup_section, d.startup_section.clone(), |ui, v| {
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
        row(ui, "Week starts on", None, &mut s.week_starts_monday, d.week_starts_monday, |ui, v| {
            menu(ui, v, &[(true, "Monday", ""), (false, "Sunday", "")])
        });
        row(ui, "Clock", None, &mut s.clock_24h, d.clock_24h, |ui, v| {
            menu(ui, v, &[(false, "12-hour (3:30pm)", ""), (true, "24-hour (15:30)", "")])
        });
    });
    group(ui, "Behaviour", |ui| {
        let help = "Show hints when you hover over controls.";
        switch_row(ui, "Tool tips", Some(help), &mut s.tool_tips, d.tool_tips);
        let tips = s.tool_tips;
        row(ui, "Hover delay", None, &mut s.tooltip_delay_ms, d.tooltip_delay_ms, |ui, v| {
            ui.add_enabled_ui(tips, |ui| super::controls::number(ui, v, TOOLTIP_DELAY_MS, " ms", 10.0))
                .inner
                .on_disabled_hover_text("Turn on tool tips first")
        });
        let help = "Errors stay visible twice as long.";
        row(ui, "Messages stay for", Some(help), &mut s.toast_secs, d.toast_secs, |ui, v| {
            super::controls::number(ui, v, TOAST_SECS, " s", 0.05)
        });
        let help = "Turn off animations for menus, panels and scrolling.";
        switch_row(ui, "Reduce motion", Some(help), &mut s.reduce_motion, d.reduce_motion);
        let help = "Underline misspelled words in notes, tasks and events; right-click one for \
                    suggestions. Uses your computer's own dictionaries.";
        switch_row(ui, "Check spelling", Some(help), &mut s.spell_check, d.spell_check);
        if s.spell_check && crate::spell::missing() {
            let why = if cfg!(target_os = "linux") {
                "No spell checker found. Install Enchant (libenchant-2) and a Hunspell dictionary, then turn this off and on."
            } else {
                "Your computer's spell checker couldn't be started."
            };
            row_warning(ui, why);
        }
    });
    group(ui, "Scrolling", |ui| {
        let help = "A mouse wheel glides instead of jumping. Trackpads always do.";
        let still = s.reduce_motion.then_some("Reduce motion turns this off");
        switch_row_if(ui, "Smooth scrolling", Some(help), &mut s.smooth_scrolling, d.smooth_scrolling, still);
        row(ui, "Mouse wheel speed", None, &mut s.wheel_speed, d.wheel_speed, |ui, v| scale_slider(ui, v, SCROLL_SPEED, "%", 5.0));
        // See `scroll::is_trackpad`.
        let help = (!cfg!(target_os = "macos")).then_some("Also for a wheel that turns freely, without clicks.");
        row(ui, "Trackpad speed", help, &mut s.trackpad_speed, d.trackpad_speed, |ui, v| scale_slider(ui, v, SCROLL_SPEED, "%", 5.0));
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
        // Show the two palettes side by side while their names fit.
        if ui.available_width() >= 580.0 {
            ui.spacing_mut().item_spacing.x = 16.0;
            ui.columns(2, |columns| {
                theme_choice(&mut columns[0], s, false);
                theme_choice(&mut columns[1], s, true);
            });
        } else {
            theme_choice(ui, s, false);
            theme_choice(ui, s, true);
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
        row(ui, "Corners", None, &mut s.corner_radius, d.corner_radius, |ui, v| {
            slider(ui, v, theme::CORNERS, " pt", 1.0)
        });
        let help = "Makes everything bigger or smaller. The zoom keys change it too, except while a note is open: there they zoom the note.";
        row(ui, "Zoom", Some(help), &mut s.zoom, d.zoom, super::zoom_slider);
        row(ui, "Sidebar width", Some("You can also drag the sidebar\u{2019}s edge."), &mut s.sidebar_width, d.sidebar_width, |ui, v| {
            slider(ui, v, 160.0..=420.0, " pt", 1.0)
        });
    });
    typing_cursor(ui, s, d);
    group(ui, "Window", |ui| {
        let changed = crate::app_icon::find(&s.app_icon).id != crate::app_icon::find(&d.app_icon).id;
        let (reset, picked) = wide_row(ui, "App icon", Some(ICON_HELP), changed, |ui| icon_choices(ui, &s.app_icon));
        if reset {
            s.app_icon.clone_from(&d.app_icon);
        } else if let Some(id) = picked {
            id.clone_into(&mut s.app_icon);
        }
        let help = "Your system\u{2019}s title bar instead of Magnetite\u{2019}s own.";
        switch_row(ui, "Standard title bar", Some(help), &mut s.standard_title_bar, d.standard_title_bar);
        if s.standard_title_bar == integrated_now {
            row_note(ui, "Applies when you reopen Magnetite.");
        }
    });
}

#[cfg(target_os = "windows")]
const ICON_HELP: &str = "Shown on the window. The taskbar shows a new one when you reopen Magnetite.";
#[cfg(target_os = "macos")]
const ICON_HELP: &str = "Shown in the Dock while Magnetite is open.";
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
const ICON_HELP: &str = "Shown on the window. Some desktops use the icon of Magnetite\u{2019}s launcher instead.";

/// The icon colourways to pick from.
fn icon_choices(ui: &mut Ui, current: &str) -> Option<&'static str> {
    const SIZE: f32 = 44.0;
    let current = crate::app_icon::find(current).id;
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 6.0);
        for c in crate::app_icon::CHOICES {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(SIZE + 8.0, SIZE + 8.0), egui::Sense::click());
            let selected = c.id == current;
            if ui.is_rect_visible(rect) {
                crate::app_icon::paint(ui, rect.shrink(4.0), c.id);
                let round = egui::CornerRadius::same((SIZE * 0.225 + 3.0) as u8);
                if selected {
                    ui.painter().rect_stroke(rect.shrink(1.0), round, egui::Stroke::new(2.0, theme::current(ui).accent), egui::StrokeKind::Inside);
                } else if response.hovered() || response.has_focus() {
                    ui.painter().rect_stroke(rect.shrink(1.0), round, egui::Stroke::new(1.0, ui.visuals().weak_text_color()), egui::StrokeKind::Inside);
                }
            }
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, c.name));
            if response.on_hover_text(c.name).clicked() && !selected {
                picked = Some(c.id);
            }
        }
    });
    picked
}

/// The text cursor, with a line of text to see it on.
fn typing_cursor(ui: &mut Ui, s: &mut Settings, d: &Settings) {
    let about = "Colour, thickness and blinking apply wherever you type. Style and height apply in notes; other fields show a line.";
    group_title(ui, "Typing cursor", Some(about));
    ui.add_space(4.0);
    caret_preview(ui, s);
    let (s, d) = (&mut s.caret, &d.caret);
    rows_card(ui, |ui| {
        row(ui, "Cursor style", None, &mut s.shape, d.shape.clone(), |ui, v| {
            let shown = Shape::from_id(v);
            let mut shape = shown;
            let response = choice(ui, &mut shape, &Shape::ALL, Shape::label);
            if shape != shown {
                *v = shape.id().to_owned();
            }
            response
        });
        let help = "A colour too close to the page\u{2019}s gives way to the text colour.";
        row(ui, "Cursor colour", Some(help), &mut s.color, d.color.clone(), |ui, v| {
            let shown = Tint::from_id(v);
            let mut tint = shown;
            let response = choice(ui, &mut tint, &Tint::ALL, Tint::label);
            if tint != shown {
                *v = tint.id().to_owned();
            }
            response
        });
        if s.tint() == Tint::Custom {
            let read = |hex: &str| theme::parse_hex(hex).unwrap_or(theme::current(ui).accent);
            let (mut color, default) = (read(&s.custom), read(&d.custom));
            let was = color;
            row(ui, "Custom colour", None, &mut color, default, |ui, v| colour_edit(ui, "caret", v));
            if color != was {
                s.custom = theme::to_hex(color);
            }
        }
        let help = (s.shape() == Shape::Block).then_some("For the line in other fields. A block is as wide as its letter.");
        row(ui, "Cursor thickness", help, &mut s.thickness, d.thickness, |ui, v| slider(ui, v, caret::THICKNESS, " pt", 0.5));
        if s.shape().has_height() {
            row(ui, "Cursor height", Some("Compared with the letters beside it."), &mut s.height, d.height, |ui, v| {
                slider(ui, v, caret::HEIGHT, "%", 5.0)
            });
        }
        let help = "It stays on while you type and once you pause for 10 seconds, which saves power.";
        switch_row(ui, "Blinking", Some(help), &mut s.blink, d.blink);
        let blinks = s.blink;
        row(ui, "Blink every", None, &mut s.period, d.period, |ui, v| {
            ui.add_enabled_ui(blinks, |ui| super::controls::number(ui, v, caret::PERIOD, " s", 0.02))
                .inner
                .on_disabled_hover_text("Turn on blinking first")
        });
    });
}

/// A few words in the note font with the cursor among them, as chosen.
fn caret_preview(ui: &mut Ui, s: &Settings) {
    let font = theme::note(s.editor_font_size.clamp(12.0, 24.0));
    let c = theme::current(ui);
    let galley = ui.painter().layout_no_wrap("The quick brown fox".to_owned(), font.clone(), c.text);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), galley.size().y + 24.0), egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, "Preview of the typing cursor"));
    if ui.is_rect_visible(rect) {
        ui.painter().rect(rect, theme::radius(), c.field, egui::Stroke::new(1.0, c.border), egui::StrokeKind::Inside);
        let pos = rect.left_top() + egui::vec2(14.0, 12.0);
        ui.painter().galley(pos, Arc::clone(&galley), c.text);
        // On the q, whose tail shows what an underline does to one.
        caret::paint(ui, caret::Look::of(&s.caret, None), &galley, pos, egui::text::CCursor::new(4), &font);
    }
}

/// Keep both choices available in every mode. The closed menu shows the
/// colours as they look now, including changes made in the editor.
fn theme_choice(ui: &mut Ui, s: &mut Settings, dark: bool) {
    let (label, default) = if dark { ("Dark theme", theme::DEFAULT_DARK) } else { ("Light theme", theme::DEFAULT_LIGHT) };
    let chosen = theme::chosen(s, dark);
    let (reset, picked) = wide_row(ui, label, None, chosen.id != default, |ui| ui.scope(|ui| {
        let width = ui.available_width();
        let mut title = egui::text::LayoutJob::default();
        let font = egui::TextStyle::Button.resolve(ui.style());
        title.append(chosen.name, 84.0, egui::TextFormat::simple(font, Color32::PLACEHOLDER));
        ui.spacing_mut().interact_size.y = 58.0;
        // egui keeps an open menu's size after it closes. At a new width
        // (resize or zoom), let it measure again so the check stays in view.
        let menu = super::controls::combo_box(ui, (label, width.round() as u32))
            .width(width).selected_text(title).truncate().show_ui(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                // Draw every option, also after the one clicked: the menu
                // opens next time at the height it had when it closed.
                let mut picked = None;
                for t in THEMES.iter().filter(|t| t.dark == dark) {
                    if theme_option(ui, t, &theme::resolve(s, t), t.id == chosen.id).clicked() {
                        ui.close();
                        picked = Some(t.id);
                    }
                }
                picked
            });
        let at = menu.response.rect.left_center() + egui::vec2(46.0, 0.0);
        let preview = egui::Rect::from_center_size(at, egui::vec2(72.0, 42.0));
        theme::paint_preview(ui.painter(), preview, &theme::resolve(s, chosen), theme::radius().min(5.0));
        menu.inner.flatten()
    }).inner);
    if let Some(id) = if reset { Some(default) } else { picked } {
        id.clone_into(if dark { &mut s.dark_theme } else { &mut s.light_theme });
        if s.theme != ThemeChoice::System {
            s.theme = if dark { ThemeChoice::Dark } else { ThemeChoice::Light };
        }
    }
}

fn theme_option(ui: &mut Ui, t: &Theme, colors: &theme::Colors, chosen: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 42.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, ui.is_enabled(), chosen, t.name));
    if ui.is_rect_visible(rect) {
        crate::widgets::paint_item_bg(ui, rect, chosen, response.hovered() || response.has_focus());
        let preview = egui::Rect::from_center_size(rect.left_center() + egui::vec2(32.0, 0.0), egui::vec2(50.0, 30.0));
        theme::paint_preview(ui.painter(), preview, colors, theme::radius().min(4.0));
        let at = rect.left_center() + egui::vec2(66.0, 0.0);
        let color = ui.visuals().text_color();
        let mut name = egui::text::LayoutJob::single_section(t.name.into(), egui::TextFormat::simple(egui::FontId::proportional(14.0), color));
        name.wrap = egui::text::TextWrapping::truncate_at_width((rect.right() - at.x - 30.0).max(1.0));
        let name = ui.painter().layout_job(name);
        ui.painter().galley(at - egui::vec2(0.0, name.size().y / 2.0), name, color);
        if chosen {
            icons::paint(ui.painter(), rect.right_center() - egui::vec2(14.0, 0.0), Icon::Check, theme::current(ui).accent);
        }
    }
    if t.credit.is_empty() { response } else { response.on_hover_text(t.credit) }
}

/// Id of the switch that shows every colour of the theme (temp memory).
pub(super) const ADVANCED_ID: &str = "settings.theme.advanced";
/// A draft to preview before changing the theme (theme id and pasted JSON).
pub(super) const IMPORT_ID: &str = "settings.theme.import";

/// The accent and, under Advanced, every colour of the theme the window
/// shows, saved as changes to that theme.
fn colours(ui: &mut Ui, s: &mut Settings, dark: bool) {
    let t = theme::chosen(s, dark);
    let mut now = theme::resolve(s, t);
    group_title(ui, "Colours", Some(&format!("Changes apply to {}.", t.name)));
    rows_card(ui, |ui| {
        let changed = now.accent != t.colors.accent;
        let (reset, swatch) = wide_row(ui, "Accent colour", None, changed, |ui| accent_swatches(ui, t, now.accent));
        if reset {
            theme::set_color(s, t, Token::Accent, t.colors.accent);
        } else if let Some(c) = swatch {
            theme::set_color(s, t, Token::Accent, c);
        }
        share_colours(ui, s, t, now);
        let advanced_id = egui::Id::new(ADVANCED_ID);
        let mut advanced = ui.data(|d| d.get_temp::<bool>(advanced_id)).unwrap_or(false);
        let label = "Advanced colours";
        let help = "Adjust interface and code colours or restore the originals.";
        action_row(ui, label, Some(help), |ui| {
            let response = button(ui, if advanced { "Hide" } else { "Show" });
            if response.clicked() {
                advanced = !advanced;
                ui.data_mut(|d| d.insert_temp(advanced_id, advanced));
            }
            response
        });
        if advanced {
            let base = base_colors(s, t);
            for token in Token::ALL.into_iter().filter(|t| *t != Token::Accent) {
                let mut value = token.get(&now);
                let default = token.get(&base);
                row(ui, token.name(), Some(token.about()), &mut value, default, |ui, v| colour_edit(ui, (t.id, token.id()), v));
                if value != token.get(&now) {
                    theme::set_color(s, t, token, value);
                    token.set(&mut now, value);
                }
            }
            // An accent chosen before themes changes every theme too.
            let edited = s.theme_colors.get(t.id).is_some_and(|m| !m.is_empty()) || s.accent != theme::LEGACY_ACCENT;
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

/// The theme's named accents as swatches, and a picker for any other.
/// Returns the colour picked.
fn accent_swatches(ui: &mut Ui, t: &Theme, current: Color32) -> Option<Color32> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (name, colour) in t.named_accents() {
            let (rect, response) = ui.allocate_exact_size(egui::vec2(22.0, 22.0), egui::Sense::click());
            let selected = colour == current;
            if ui.is_rect_visible(rect) {
                let c = rect.center();
                ui.painter().circle_filled(c, 8.5, colour);
                if selected {
                    ui.painter().circle_stroke(c, 10.5, egui::Stroke::new(1.5, ui.visuals().strong_text_color()));
                } else if response.hovered() || response.has_focus() {
                    ui.painter().circle_stroke(c, 10.5, egui::Stroke::new(1.0, ui.visuals().weak_text_color()));
                }
            }
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, name));
            if response.on_hover_text(name).clicked() {
                picked = Some(colour);
            }
        }
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(egui::vec2(138.0, 28.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut value = current;
            colour_edit(ui, (t.id, Token::Accent.id()), &mut value).on_hover_text("Type an accent colour in hex");
            // A partial hex edit changes the text, but must not replace
            // a legacy accent shared by all themes with a per-theme override.
            if value != current {
                picked = Some(value);
            }
        });
    });
    picked
}

/// A colour: a swatch that opens a picker, and its hex code to type. `key`:
/// which colour it is.
fn colour_edit(ui: &mut Ui, key: impl std::hash::Hash + std::fmt::Debug, value: &mut Color32) -> Response {
    let id = egui::Id::new(("settings.theme.hex", key));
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

/// Sharing sits alongside the accent, so importing a palette never needs
/// a trip through every individual colour. Only Apply changes the theme.
fn share_colours(ui: &mut Ui, s: &mut Settings, t: &Theme, now: theme::Colors) {
    let id = egui::Id::new(IMPORT_ID);
    let mut draft = ui.data_mut(|d| d.remove_temp::<(&'static str, String)>(id)).filter(|(name, _)| *name == t.id);
    let mut opened = false;
    action_row(ui, "Share colours", Some("Copy this palette or import colours from JSON."), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let response = button(ui, if draft.is_some() { "Cancel" } else { "Import…" });
        if response.clicked() {
            opened = draft.is_none();
            draft = opened.then(|| (t.id, String::new()));
        }
        if button(ui, "Copy").on_hover_text("Copy this theme’s colours as JSON").clicked() {
            ui.ctx().copy_text(export(&now));
        }
        response
    });
    let Some((_, mut text)) = draft else { return };
    let field = ui.add(egui::TextEdit::singleline(&mut text)
        .id(id.with("text"))
        .desired_width(f32::INFINITY)
        .char_limit(4096)
        .margin(egui::Margin::symmetric(10, 6))
        .font(egui::TextStyle::Monospace)
        .hint_text(r##"Paste colours, e.g. {"accent": "#82b1ff"}"##));
    if opened {
        field.request_focus();
    }
    ui.add_space(8.0);
    let colours = import(&text);
    let mut preview = now;
    for &(token, value) in &colours {
        token.set(&mut preview, value);
    }
    let apply = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(72.0, 42.0), egui::Sense::hover());
        theme::paint_preview(ui.painter(), rect, &preview, theme::radius().min(5.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let apply = ui.add_enabled_ui(!colours.is_empty(), |ui| super::controls::primary_button(ui, "Apply")).inner;
            let message = match colours.len() {
                0 if text.trim().is_empty() => format!("Preview for {}", t.name),
                0 => "No valid colours found.".to_owned(),
                1 => format!("1 colour for {}", t.name),
                n => format!("{n} colours for {}", t.name),
            };
            super::controls::muted(ui, &message);
            apply.clicked()
        }).inner
    }).inner;
    ui.add_space(10.0);
    if apply {
        for (token, value) in colours {
            theme::set_color(s, t, token, value);
        }
    } else {
        ui.data_mut(|d| d.insert_temp(id, (t.id, text)));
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
        let help = "The button that shows two panes side by side. Its keys still work.";
        switch_row(ui, "Split screen button", Some(help), &mut s.top_bar.split, d.top_bar.split);
    });
    group(ui, "Split screen", |ui| {
        let help = "What the second pane shows when you open it.";
        row(ui, "Opens with", Some(help), &mut s.split_opens, d.split_opens.clone(), |ui, v| {
            let shown = SplitOpens::from_id(v);
            let mut opens = shown;
            let response = choice(ui, &mut opens, &SplitOpens::ALL, SplitOpens::label);
            if opens != shown {
                *v = opens.id().to_owned();
            }
            response
        });
    });
    notice(ui, "The sidebar button and Settings always stay in the top bar. Keyboard shortcuts are on the Shortcuts page.");
    layout_group::<TaskNav>(ui, "Tasks sidebar", &mut s.task_sidebar, &d.task_sidebar, |i| i.icon());
    layout_group::<NoteNav>(ui, "Notes sidebar", &mut s.note_sidebar, &d.note_sidebar, |i| i.icon());
    home_group::<TaskHome>(ui, "Tasks home page", s);
    home_group::<CalendarHome>(ui, "Calendar home page", s);
    home_group::<NoteHome>(ui, "Notes home page", s);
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

/// The sections of a home page, as in the page's own Customize menu.
fn home_group<S: HomeSection>(ui: &mut Ui, title: &str, s: &mut Settings) {
    group_title(ui, title, Some("Empty sections stay out of the way. The arrows change their order."));
    card(ui, |ui| {
        ui.push_id(title, |ui| {
            if let Some(layout) = crate::home::sections_list::<S>(ui, s) {
                *S::layout_mut(s) = layout;
            }
        });
        ui.add_space(8.0);
        let changed = *S::layout(s) != SidebarLayout::default();
        let restore = ui.add_enabled_ui(changed, |ui| button(ui, &format!("Restore the {}", title.to_lowercase()))).inner;
        if restore.on_disabled_hover_text("It has its default sections and order").clicked() {
            *S::layout_mut(s) = SidebarLayout::default();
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
        assert_ne!(theme::resolve(&s, t).accent, t.colors.accent, "the old accent shows first");
        // Colours copied from the theme as it comes, accent included.
        for (token, value) in import(&export(&t.colors)) {
            theme::set_color(&mut s, t, token, value);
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
