//! What every Settings page is built from, so all pages look and behave the
//! same way: a header, groups of rows, and in each row a label with
//! a short description under it (and a reset arrow once it differs from the
//! default) on the left, and one control on the right.
//!
//! Which control a setting gets:
//! * on or off: [`switch_row`];
//! * one of several choices: a menu, [`choice`] (or [`menu`] when the
//!   choices need a hint each). Every choice is a menu, however few;
//! * a size judged by eye (zoom, widths, heights): [`slider`]; a count or a
//!   duration: [`number`];
//! * an action: [`button`]; the one main action of a page: [`primary_button`];
//!   one that removes or resets something: [`danger_button`]. All are as tall.
//!
//! Menus, fields, numbers and sliders are all [`CONTROL_W`] wide and end at
//! the group's right edge, so a page reads as two clean columns. The
//! description is one short sentence: what the setting does, and what to
//! know before changing it. A setting that can slow Magnetite or use more
//! memory says so in a [`row_warning`] under it while it is set that way.

use eframe::egui::{self, Color32, Response, RichText, Ui};

use super::SettingsTab;
use crate::icons::{self, Icon};
use crate::notes::bullets::{self, Bullets};
use crate::theme;

/// Width of menus, text fields, numbers and sliders, so controls line up.
pub(super) const CONTROL_W: f32 = 200.0;
/// The narrowest a control gets in a narrow window.
const MIN_CONTROL_W: f32 = 100.0;
/// Space between the label and control columns.
const GAP: f32 = 16.0;
/// Height of every control and button.
pub(super) const ROW_H: f32 = 28.0;
/// Space above and below a row's contents.
const ROW_PAD: f32 = 10.0;
/// Space between a card's edge and its rows.
const CARD_PAD: i8 = 16;
/// The row a search result asked to show, and when (temp memory).
pub(super) const HIGHLIGHT_ID: &str = "settings.highlight";
/// The page whose "Restore defaults" is waiting for a yes (temp memory).
pub(super) const RESTORE_ID: &str = "settings.restore";
/// How long a row found by search stays marked, in seconds.
const HIGHLIGHT_SECS: f64 = 2.0;

/// What a page can ask of the window besides changing settings.
#[derive(Default)]
pub(super) struct Jump {
    /// Show another page, and mark one of its rows.
    pub to: Option<(SettingsTab, Option<&'static str>)>,
}

impl Jump {
    /// A link to another page (and a row on it), in the control column.
    pub(super) fn link(&mut self, ui: &mut Ui, text: &str, tab: SettingsTab, row: Option<&'static str>) {
        if ui.link(text).clicked() {
            self.to = Some((tab, row));
        }
    }
}

/// Width for a menu, field or slider: [`CONTROL_W`], or less in a window
/// too narrow for it beside its label, so nothing is cut off.
pub(super) fn control_w(ui: &Ui) -> f32 {
    let room = ui.available_width();
    if room.is_finite() { room.min(CONTROL_W) } else { CONTROL_W }
}

/// Width of a row's control column: [`CONTROL_W`], or less in a narrow
/// window, so the label keeps at least half the row.
fn column_w(row: f32) -> f32 {
    CONTROL_W.min((row * 0.5).max(MIN_CONTROL_W)).min(row)
}

/// A drop-down menu that looks like every other one: as wide as the other
/// controls, with the same arrow.
pub(super) fn combo_box(ui: &Ui, id: impl egui::AsIdSalt) -> egui::ComboBox {
    egui::ComboBox::from_id_salt(id).width(control_w(ui)).height(360.0).icon(chevron)
}

/// The page's name and what it is for.
pub(super) fn page_header(ui: &mut Ui, title: &str, about: &str) {
    ui.label(RichText::new(title).font(theme::bold(18.0)).color(ui.visuals().strong_text_color())).on_hover_text(about);
}

/// Wrapped secondary text.
pub(super) fn muted(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().weak_text_color())).wrap());
}

/// A paragraph under a group, for what concerns the whole group.
pub(super) fn notice(ui: &mut Ui, text: &str) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().weak_text_color())).wrap());
    });
}

/// A titled group of rows.
pub(super) fn group(ui: &mut Ui, title: &str, rows: impl FnOnce(&mut Ui)) {
    group_about(ui, title, None, rows);
}

/// [`group`] with a line under its title saying what the rows have in common.
pub(super) fn group_about(ui: &mut Ui, title: &str, about: Option<&str>, rows: impl FnOnce(&mut Ui)) {
    group_title(ui, title, about);
    rows_card(ui, rows);
}

/// Use the page background for ordinary controls, with a thin line between rows.
pub(super) fn rows_card(ui: &mut Ui, rows: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        rows(ui);
    });
}

/// A group's title, for a card that holds something other than rows.
pub(super) fn group_title(ui: &mut Ui, title: &str, about: Option<&str>) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).font(theme::bold(13.0)).color(ui.visuals().weak_text_color()));
    if let Some(about) = about {
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            ui.add(egui::Label::new(RichText::new(about).small().color(ui.visuals().weak_text_color())).wrap());
        });
    }
    ui.add_space(2.0);
}

/// The frame of a card: its fill, border and corners. `pad_y`: space above
/// and below what it holds.
fn frame(ui: &Ui, pad_y: i8) -> egui::Frame {
    let c = theme::current(ui);
    egui::Frame::new()
        .fill(c.surface)
        .stroke(egui::Stroke::new(1.0, c.border))
        .corner_radius(theme::card_radius())
        .inner_margin(egui::Margin { left: CARD_PAD, right: CARD_PAD, top: pad_y, bottom: pad_y })
}

/// The card every group sits on, for what isn't rows (lists, previews).
pub(super) fn card<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> R {
    frame(ui, 12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        })
        .inner
}

/// One setting: its label (with `help` under it and a reset arrow while it
/// differs from `default`) and the control `edit` adds.
pub(super) fn row<T: PartialEq>(
    ui: &mut Ui,
    label: &str,
    help: Option<&str>,
    value: &mut T,
    default: T,
    edit: impl FnOnce(&mut Ui, &mut T) -> Response,
) -> Response {
    let changed = (*value != default).then_some(DEFAULT);
    let (caption, reset, control) = layout_row(ui, label, help, changed, |ui| edit(ui, value));
    if reset {
        *value = default;
    }
    control.labelled_by(caption.id)
}

/// A setting of one note or list: its `own` choice, or the app's
/// while it has none. The arrow shows, and gives up, a choice of its own.
pub(super) fn own_row<T: PartialEq + Copy>(ui: &mut Ui, label: &str, own: &mut Option<T>, app: T, edit: impl FnOnce(&mut Ui, &mut T) -> Response) {
    let shown = own.unwrap_or(app);
    let mut value = shown;
    let changed = own.is_some().then_some("Use the app's setting");
    let (caption, reset, control) = layout_row(ui, label, None, changed, |ui| edit(ui, &mut value));
    if value != shown {
        *own = Some(value);
    }
    if reset {
        *own = None;
    }
    control.labelled_by(caption.id);
}

/// A row with a switch.
pub(super) fn switch_row(ui: &mut Ui, label: &str, help: Option<&str>, value: &mut bool, default: bool) -> Response {
    switch_row_if(ui, label, help, value, default, None)
}

/// [`switch_row`], greyed out while `blocked` says why.
pub(super) fn switch_row_if(ui: &mut Ui, label: &str, help: Option<&str>, value: &mut bool, default: bool, blocked: Option<&str>) -> Response {
    row(ui, label, help, value, default, |ui, v| {
        let id = egui::Id::new(("settings.switch", label));
        let response = ui.add_enabled_ui(blocked.is_none(), |ui| switch_with_id(ui, id, v, label)).inner;
        match blocked {
            Some(why) => response.on_disabled_hover_text(why),
            None => response,
        }
    })
}

/// A row whose control is an action rather than a value (a button).
pub(super) fn action_row(ui: &mut Ui, label: &str, help: Option<&str>, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    let (caption, _, control) = layout_row(ui, label, help, None, add);
    control.labelled_by(caption.id)
}

/// A row that holds more than one control (a list of switches, say): its
/// label and description across the card, and `body` under them.
pub(super) fn wide_row<R>(ui: &mut Ui, label: &str, help: Option<&str>, changed: bool, body: impl FnOnce(&mut Ui) -> R) -> (bool, R) {
    #[cfg(test)]
    DRAWN.with(|d| d.borrow_mut().push(label.to_owned()));
    divider(ui);
    let top = ui.cursor().top();
    ui.add_space(ROW_PAD);
    let reset = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.add(egui::Label::new(label).wrap());
            reset_arrow(ui, label, changed)
        })
        .inner;
    if let Some(help) = help {
        ui.add_space(1.0);
        description(ui, help);
    }
    ui.add_space(8.0);
    let inner = body(ui);
    ui.add_space(ROW_PAD);
    let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top());
    mark_found(ui, label, rect);
    (reset, inner)
}

/// A line between two rows of a card (none above the first).
pub(super) fn divider(ui: &mut Ui) {
    if ui.cursor().top() > ui.min_rect().top() + 0.5 {
        let y = ui.cursor().top();
        let x = ui.max_rect().x_range();
        let color = theme::current(ui).border;
        ui.painter().hline(x, y, theme::divider(color));
    }
}

/// A row's description, under its label.
fn description(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(DESCRIPTION_SIZE).color(ui.visuals().weak_text_color())).wrap());
}

/// Lays out one row: the label and description on the left, vertically
/// centred, and the control on the right. Returns the label, whether its
/// reset arrow was clicked, and the control. `changed`: what that arrow
/// does, while there is something to undo.
fn layout_row(ui: &mut Ui, label: &str, help: Option<&str>, changed: Option<&str>, control: impl FnOnce(&mut Ui) -> Response) -> (Response, bool, Response) {
    #[cfg(test)]
    DRAWN.with(|d| d.borrow_mut().push(label.to_owned()));
    divider(ui);
    // A row needs a bounded width: in a layout without one it takes room
    // for three controls rather than laying out to infinity.
    let width = Some(ui.available_width()).filter(|w| w.is_finite()).unwrap_or(3.0 * CONTROL_W);
    let control_w = column_w(width);
    let label_w = (width - control_w - GAP).max(60.0);
    // Laid out first, so the row is as tall as its text and the control can
    // sit in its middle; then painted where they fit.
    let v = ui.visuals();
    let (text_color, weak) = (v.text_color(), v.weak_text_color());
    let body = egui::TextStyle::Body.resolve(ui.style());
    let title = ui.painter().layout(label.to_owned(), body, text_color, label_w - RESET_W);
    let desc = help.map(|h| ui.painter().layout(h.to_owned(), egui::FontId::proportional(DESCRIPTION_SIZE), weak, label_w));
    let desc_h = desc.as_ref().map_or(0.0, |d| 3.0 + d.size().y);
    let text_h = title.size().y + desc_h;
    let height = text_h.max(ROW_H) + 2.0 * ROW_PAD;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let top = rect.center().y - text_h / 2.0;
    let title_rect = egui::Rect::from_min_size(egui::pos2(rect.left(), top), title.size());
    let caption = ui.interact(title_rect, ui.id().with(("settings.label", label)), egui::Sense::hover());
    caption.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    let arrow = egui::Rect::from_min_size(egui::pos2(title_rect.right() + 4.0, title_rect.center().y - 9.0), egui::vec2(20.0, 18.0));
    let reset = ui.scope_builder(egui::UiBuilder::new().max_rect(arrow), |ui| undo_arrow(ui, label, changed)).inner;
    if ui.is_rect_visible(rect) {
        ui.painter().galley(title_rect.min, title, text_color);
        if let Some(desc) = desc {
            ui.painter().galley(egui::pos2(rect.left(), title_rect.bottom() + 3.0), desc, weak);
        }
    }
    let control_rect = egui::Rect::from_min_max(egui::pos2(rect.right() - control_w, rect.top()), rect.right_bottom());
    let control = ui
        .scope_builder(egui::UiBuilder::new().max_rect(control_rect).layout(egui::Layout::right_to_left(egui::Align::Center)), |ui| {
            // Numbers and other sized controls fill the column, and every
            // control is as tall as the others.
            ui.spacing_mut().interact_size = egui::vec2(control_w, ROW_H);
            ui.spacing_mut().combo_width = control_w;
            control(ui)
        })
        .inner;
    // The scopes above moved the cursor to their own bottoms, which can be
    // above the row's: put it back under the whole row.
    ui.advance_cursor_after_rect(rect);
    #[cfg(test)]
    CONTROLS.with(|c| c.borrow_mut().push((label.to_owned(), control.rect, ui.clip_rect())));
    mark_found(ui, label, rect);
    (caption, reset, control)
}

/// Room the reset arrow takes beside a label.
const RESET_W: f32 = 26.0;
/// Text size of a row's description.
const DESCRIPTION_SIZE: f32 = 13.0;

/// The arrow that puts a setting back to its default. It holds its place
/// while hidden, so nothing beside it moves.
pub(super) fn reset_arrow(ui: &mut Ui, label: &str, changed: bool) -> bool {
    undo_arrow(ui, label, changed.then_some(DEFAULT))
}

/// What the arrow does in Settings.
const DEFAULT: &str = "Restore the default";

/// [`reset_arrow`], shown while there is something it `does`.
fn undo_arrow(ui: &mut Ui, label: &str, does: Option<&str>) -> bool {
    let (_, rect) = ui.allocate_space(egui::vec2(20.0, 18.0));
    let Some(does) = does else { return false };
    let id = egui::Id::new(("settings.reset", label));
    let response = ui.interact(rect, id, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), format!("Reset {label}")));
    let active = response.hovered() || response.has_focus();
    let style = ui.style().interact(&response);
    if active {
        ui.painter().rect_filled(rect, theme::radius(), style.weak_bg_fill);
    }
    let tint = if active { style.fg_stroke.color } else { ui.visuals().hyperlink_color };
    let stroke = egui::Stroke::new(1.3, tint);
    let p = |x: f32, y: f32| rect.center() + egui::vec2(x * 0.85, y * 0.85);
    let painter = ui.painter();
    painter.line_segment([p(-6.0, -3.0), p(1.0, -3.0)], stroke);
    painter.line_segment([p(-6.0, -3.0), p(-2.0, -7.0)], stroke);
    painter.line_segment([p(-6.0, -3.0), p(-2.0, 1.0)], stroke);
    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
        [p(1.0, -3.0), p(8.0, -3.0), p(8.0, 5.0), p(1.0, 5.0)],
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    painter.line_segment([p(1.0, 5.0), p(-1.0, 5.0)], stroke);
    response.on_hover_ui(|ui| {
        ui.label(format!("{does} for {label}"));
    })
    .clicked()
}

/// An on/off switch, tinted with the accent colour while on.
pub(super) fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let id = ui.next_auto_id();
    switch_with_id(ui, id, on, label)
}

/// Width of a switch.
pub(super) const SWITCH_W: f32 = 36.0;

fn switch_with_id(ui: &mut Ui, id: egui::Id, on: &mut bool, label: &str) -> Response {
    let size = egui::vec2(SWITCH_W, 20.0);
    let (_, rect) = ui.allocate_space(size);
    let mut response = ui.interact(rect, id, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *on, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(id, *on);
        let c = theme::current(ui);
        let off = theme::mix(c.surface, c.text, 0.32);
        let track = Color32::from(egui::lerp(egui::Rgba::from(off)..=egui::Rgba::from(c.accent), t));
        let fill = if response.hovered() { theme::mix(track, c.text, 0.08) } else { track };
        let fill = if ui.is_enabled() { fill } else { fill.gamma_multiply(0.5) };
        let radius = rect.height() / 2.0;
        ui.painter().rect_filled(rect, radius, fill);
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        let knob = egui::pos2(x, rect.center().y);
        ui.painter().circle_filled(knob + egui::vec2(0.0, 0.6), radius - 2.0, Color32::from_black_alpha(36));
        let thumb = if *on { crate::widgets::contrast_text(c.accent) } else { Color32::WHITE };
        ui.painter().circle_filled(knob, radius - 2.5, thumb);
        if response.has_focus() {
            ui.painter().rect_stroke(rect.expand(2.0), radius + 2.0, egui::Stroke::new(1.5, c.accent), egui::StrokeKind::Outside);
        }
    }
    #[cfg(test)]
    SWITCHES.with(|s| s.borrow_mut().push((label.to_owned(), rect)));
    response
}

/// The chevron of every menu in Settings.
fn chevron(ui: &Ui, rect: egui::Rect, visuals: &egui::style::WidgetVisuals, _open: bool) {
    icons::paint_sized(ui.painter(), rect.center(), Icon::Chevron, visuals.fg_stroke.color, 18.0);
}

/// A menu of choices, as wide as the other controls.
pub(super) fn choice<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[T], label: impl Fn(T) -> &'static str) -> Response {
    combo_box(ui, ui.next_auto_id())
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, label(option));
            }
        })
        .response
}

/// A menu of choices with a hint each: `(value, label, hint)`, where an
/// empty hint shows none.
pub(super) fn menu<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str, &str)]) -> Response {
    let current = options.iter().find(|o| o.0 == *value).map_or("", |o| o.1);
    combo_box(ui, ui.next_auto_id())
        .selected_text(current)
        .show_ui(ui, |ui| {
            for &(option, label, tip) in options {
                let response = ui.selectable_value(value, option, label);
                if !tip.is_empty() {
                    response.on_hover_text(tip);
                }
            }
        })
        .response
}

/// A menu button showing the bullets of a bulleted list, that opens the
/// choice of them.
pub(super) fn bullet_menu(ui: &mut Ui, value: &mut Bullets) -> Response {
    let size = egui::vec2(control_w(ui), ROW_H);
    let response = ui.add_sized(size, egui::Button::new(""));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, ui.is_enabled(), value.label()));
    let rect = response.rect;
    let color = ui.style().interact(&response).text_color();
    bullets::paint_row(ui.painter(), rect.left_center() + egui::vec2(4.0, 0.0), *value, color);
    icons::paint_sized(ui.painter(), egui::pos2(rect.right() - 15.0, rect.center().y), Icon::Chevron, color, 18.0);
    egui::Popup::menu(&response).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
        if bullets::picker(ui, value) {
            ui.close();
        }
    });
    response
}

/// A number typed or dragged, with its unit. Existing values outside
/// `range` are shown as they are, never clamped just by drawing.
pub(super) fn number<T: egui::emath::Numeric>(ui: &mut Ui, value: &mut T, range: std::ops::RangeInclusive<T>, suffix: &str, speed: f64) -> Response {
    let drag = egui::DragValue::new(value).range(range).clamp_existing_to_range(false).speed(speed).suffix(suffix);
    // "4.5 s", not "4.50 s"; whole numbers stay whole.
    ui.add(if T::INTEGRAL { drag } else { drag.max_decimals(1) })
}

/// A slider with its value beside it, as wide as the other controls.
pub(super) fn slider<T: egui::emath::Numeric>(ui: &mut Ui, value: &mut T, range: std::ops::RangeInclusive<T>, suffix: &str, step: f64) -> Response {
    let decimals = if T::INTEGRAL { 0 } else { 1 };
    sized_slider(ui, egui::Slider::new(value, range).step_by(step).max_decimals(decimals).suffix(suffix))
}

/// [`slider`] for a multiple of something: twice as much is as far from the
/// middle as half as much.
pub(super) fn scale_slider(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, step: f64) -> Response {
    sized_slider(ui, egui::Slider::new(value, range).logarithmic(true).step_by(step).max_decimals(1).suffix(suffix))
}

fn sized_slider(ui: &mut Ui, slider: egui::Slider<'_>) -> Response {
    const VALUE_W: f32 = 64.0;
    let width = control_w(ui);
    ui.spacing_mut().interact_size.x = VALUE_W;
    ui.spacing_mut().slider_width = (width - VALUE_W - ui.spacing().item_spacing.x).max(40.0);
    ui.add(slider.clamping(egui::SliderClamping::Edits))
}

/// A slider for a scale, shown as a percentage.
pub(super) fn percent(ui: &mut Ui, value: &mut f32, range: std::ops::RangeInclusive<f32>) -> Response {
    let mut shown = (*value * 100.0).round();
    let response = slider(ui, &mut shown, range.start() * 100.0..=range.end() * 100.0, "%", 5.0);
    if response.changed() {
        *value = shown / 100.0;
    }
    response
}

/// How to reach one side of a page's margins, and what it is called.
pub(super) type Side<M> = (&'static str, fn(&mut M) -> &mut f32);

/// The margins of a page: a menu of `presets`, with a number for each of
/// its `sides` under them.
pub(super) fn margins<M: Copy + PartialEq>(
    ui: &mut Ui,
    value: &mut M,
    presets: &[(&str, M)],
    sides: &[Side<M>],
    range: std::ops::RangeInclusive<f32>,
) -> Response {
    let current = presets.iter().find(|p| p.1 == *value).map_or("Custom", |p| p.0);
    combo_box(ui, ui.next_auto_id())
        .selected_text(current)
        // Setting one side is seldom the last thing to do in it.
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            for &(name, preset) in presets {
                if ui.selectable_label(*value == preset, name).clicked() {
                    *value = preset;
                    ui.close();
                }
            }
            ui.separator();
            for (name, side) in sides {
                ui.horizontal(|ui| {
                    // In line with the names above.
                    ui.add_space(ui.spacing().button_padding.x);
                    let label = ui.label(*name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().interact_size.x = 80.0;
                        let field = egui::DragValue::new(side(value))
                            .range(range.clone())
                            .clamp_existing_to_range(false)
                            .suffix(" pt")
                            .custom_formatter(|points, _| ((points * 10.0).round() / 10.0).to_string())
                            .custom_parser(parse_points)
                            // "1" of "1 in" is not a margin yet.
                            .update_while_editing(false);
                        ui.add(field).labelled_by(label.id).on_hover_text("Drag, or type a size such as 40, 1 in, 2 cm or 15 mm");
                    });
                });
            }
        })
        .response
}

/// A length in points, typed with or without a unit: "54", "0.75 in", "2 cm".
fn parse_points(text: &str) -> Option<f64> {
    let text = text.trim().to_ascii_lowercase();
    let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic() || matches!(c, '"' | '\u{201d}'));
    let points = match &text[number.len()..] {
        "" | "pt" => 1.0,
        "in" | "inch" | "inches" | "\"" | "\u{201d}" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        _ => return None,
    };
    let number: f64 = number.trim().replace(',', ".").parse().ok()?;
    number.is_finite().then_some(number * points)
}

/// A one-line text field, as wide as the other controls.
pub(super) fn text_field(ui: &mut Ui, value: &mut String, hint: &str) -> Response {
    ui.add(egui::TextEdit::singleline(value).desired_width(control_w(ui)).margin(egui::Margin::symmetric(8, 5)).hint_text(hint))
}

/// A button for an action.
pub(super) fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(egui::vec2(0.0, ROW_H)))
}

/// The main action of a page, in the accent colour.
pub(super) fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let accent = ui.visuals().hyperlink_color;
    let label = RichText::new(text).color(crate::widgets::contrast_text(accent));
    ui.add(egui::Button::new(label).fill(accent).stroke(egui::Stroke::NONE).min_size(egui::vec2(0.0, ROW_H)))
}

/// An action that removes something or can't be taken back.
pub(super) fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let red = theme::current(ui).danger;
    let label = RichText::new(text).color(crate::widgets::contrast_text(red));
    ui.add(egui::Button::new(label).fill(red).stroke(egui::Stroke::NONE).min_size(egui::vec2(0.0, ROW_H)))
}

/// Secondary text under the row above, part of that row.
pub(super) fn row_note(ui: &mut Ui, text: &str) {
    ui.add_space(-ROW_PAD + 2.0);
    ui.add(egui::Label::new(RichText::new(text).size(DESCRIPTION_SIZE).color(ui.visuals().weak_text_color())).wrap());
    ui.add_space(ROW_PAD);
}

/// What the setting in the row above costs while it is set this way: it
/// can slow Magnetite down or use more memory, disk or power.
pub(super) fn row_warning(ui: &mut Ui, text: &str) {
    ui.add_space(-ROW_PAD + 2.0);
    warning(ui, text);
    ui.add_space(ROW_PAD);
}

/// A warning icon and text.
pub(super) fn warning(ui: &mut Ui, text: &str) {
    let color = theme::warn(ui.visuals().dark_mode);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(14.0, 16.0), egui::Sense::hover());
        icons::paint_sized(ui.painter(), rect.center(), Icon::Warning, color, 12.0);
        ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
    });
}

/// A searchable part of a page that isn't a row (a list of items, say),
/// drawn in `rect`: search can find and mark it like a row.
pub(super) fn target(ui: &mut Ui, label: &str, rect: egui::Rect) {
    #[cfg(test)]
    DRAWN.with(|d| d.borrow_mut().push(label.to_owned()));
    mark_found(ui, label, rect);
}

/// Marks the row a search result pointed to, and scrolls it into view once.
fn mark_found(ui: &mut Ui, label: &str, rect: egui::Rect) {
    let id = egui::Id::new(HIGHLIGHT_ID);
    let Some((wanted, since, scrolled)) = ui.data(|d| d.get_temp::<(String, f64, bool)>(id)) else { return };
    if wanted != label {
        return;
    }
    let age = ui.input(|i| i.time) - since;
    if age > HIGHLIGHT_SECS {
        ui.data_mut(|d| d.remove::<(String, f64, bool)>(id));
        return;
    }
    let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range()).expand2(egui::vec2(8.0, 0.0));
    if !scrolled {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
        ui.data_mut(|d| d.insert_temp(id, (wanted, since, true)));
        // Once more when the mark should go: no repaints in between.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(HIGHLIGHT_SECS - age + 0.05));
    }
    let accent = ui.visuals().hyperlink_color;
    ui.painter().rect_filled(rect, theme::radius(), accent.gamma_multiply(0.14));
    ui.painter().rect_stroke(rect, theme::radius(), egui::Stroke::new(1.0, accent.gamma_multiply(0.6)), egui::StrokeKind::Inside);
}

/// Ask for `label` on the page about to show to be marked and scrolled to.
pub(super) fn find_row(ctx: &egui::Context, label: &str) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(HIGHLIGHT_ID), (label.to_owned(), now, false)));
}

/// "Restore defaults…" at the end of a page. It asks first; returns true
/// once the user said yes. `changed`: something on the page differs from
/// its default.
pub(super) fn restore_footer(ui: &mut Ui, tab: SettingsTab, changed: bool) -> bool {
    let id = egui::Id::new(RESTORE_ID);
    let asking = ui.data(|d| d.get_temp::<SettingsTab>(id)) == Some(tab);
    ui.add_space(16.0);
    let mut confirmed = false;
    if asking && changed {
        // Keep the confirmation visible when the original button was at the fold.
        let answer = ui.horizontal_wrapped(|ui| {
            if danger_button(ui, "Restore defaults").clicked() {
                confirmed = true;
                ui.data_mut(|d| d.remove::<SettingsTab>(id));
            }
            if button(ui, "Cancel").clicked() {
                ui.data_mut(|d| d.remove::<SettingsTab>(id));
            }
            ui.label("Put every setting on this page back to its default?");
        });
        if ui.data_mut(|d| d.remove_temp::<bool>(id.with("reveal"))).is_some() {
            ui.scroll_to_rect_animation(answer.response.rect, None, egui::style::ScrollAnimation::none());
        }
    } else {
        let response = ui
            .add_enabled_ui(changed, |ui| button(ui, "Restore defaults\u{2026}"))
            .inner
            .on_hover_text("Reset only this page after confirmation.")
            .on_disabled_hover_text("Everything on this page has its default");
        if response.clicked() {
            ui.data_mut(|d| {
                d.insert_temp(id, tab);
                d.insert_temp(id.with("reveal"), true);
            });
        }
    }
    ui.add_space(8.0);
    confirmed
}

/// Shown at the top of a section's page while the section is off.
pub(super) fn section_off(ui: &mut Ui, name: &str, on: &mut bool) {
    ui.add_space(8.0);
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let color = theme::warn(ui.visuals().dark_mode);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::hover());
            icons::paint(ui.painter(), rect.center(), Icon::Info, color);
            ui.label(format!("{name} is turned off. These settings apply once it is on again."));
            if button(ui, &format!("Turn {name} on")).clicked() {
                *on = true;
            }
        });
    });
}

/// Rows with a switch, an icon and a name, for choosing which items show
/// and in which order. The first `movable` rows can move up and down among
/// themselves. Returns the change made.
pub(crate) fn order_list<T: crate::customize::LayoutItem>(
    ui: &mut Ui,
    id_salt: &str,
    rows: &[(T, bool)],
    movable: usize,
    name_of: impl Fn(T) -> &'static str,
    paint: impl Fn(&Ui, egui::Pos2, T, Color32),
) -> Option<ListEdit> {
    let mut edit = None;
    ui.push_id(id_salt, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        for (i, (item, shown)) in rows.iter().enumerate() {
            if i > 0 {
                let y = ui.cursor().top();
                ui.painter().hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, theme::current(ui).border));
            }
            ui.allocate_ui_with_layout(egui::vec2(width, ROW_H + 8.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_size(egui::vec2(width, ROW_H + 8.0));
                let name = name_of(*item);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                let color = if *shown { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
                paint(ui, rect.center(), *item, color);
                ui.add_space(4.0);
                let label = ui.add(egui::Label::new(RichText::new(name).color(color)).sense(egui::Sense::click()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut on = *shown;
                    let tip = if *shown { format!("{name} is shown") } else { format!("{name} is hidden") };
                    let check = switch(ui, &mut on, name).on_hover_text(tip).labelled_by(label.id);
                    if check.changed() || label.clicked() {
                        edit = Some(ListEdit::Toggle(i));
                    }
                    if i < movable {
                        ui.add_space(8.0);
                        let muted = ui.visuals().weak_text_color();
                        let down = ui.add_enabled_ui(i + 1 < movable, |ui| icons::small_button(ui, Icon::ArrowDown, muted, &format!("Move {name} down"))).inner;
                        let up = ui.add_enabled_ui(i > 0, |ui| icons::small_button(ui, Icon::ArrowUp, muted, &format!("Move {name} up"))).inner;
                        if down.clicked() {
                            edit = Some(ListEdit::Down(i));
                        }
                        if up.clicked() {
                            edit = Some(ListEdit::Up(i));
                        }
                    }
                });
            });
        }
    });
    edit
}

/// A change made in an [`order_list`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListEdit {
    Toggle(usize),
    /// Swap with the row above.
    Up(usize),
    Down(usize),
}

pub(super) fn apply_edit<T>(rows: &mut [(T, bool)], edit: ListEdit) {
    match edit {
        ListEdit::Toggle(i) => rows[i].1 = !rows[i].1,
        ListEdit::Up(i) => rows.swap(i - 1, i),
        ListEdit::Down(i) => rows.swap(i, i + 1),
    }
}

#[cfg(test)]
thread_local! {
    /// The labels of the rows drawn (tests check them against the search index).
    pub(super) static DRAWN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Where each switch was drawn, by its label.
    pub(super) static SWITCHES: std::cell::RefCell<Vec<(String, egui::Rect)>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Each row's control and the visible area it was drawn in, by its label.
    pub(super) static CONTROLS: std::cell::RefCell<Vec<(String, egui::Rect, egui::Rect)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_are_read_in_the_units_people_type() {
        let points = |text| parse_points(text).map(|p| (p * 100.0).round() / 100.0);
        for (text, expected) in [
            ("54", 54.0),
            ("54 pt", 54.0),
            (" .75in ", 54.0),
            ("1 Inch", 72.0),
            ("1\"", 72.0),
            ("2,54 cm", 72.0),
            ("25.4mm", 72.0),
            ("0", 0.0),
        ] {
            assert_eq!(points(text), Some(expected), "{text:?}");
        }
        for text in ["", "in", "wide", "5 px", "1 in 2", "inf", "nan"] {
            assert_eq!(points(text), None, "{text:?}");
        }
    }
}
