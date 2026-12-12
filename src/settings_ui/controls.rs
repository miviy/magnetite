//! What every Settings page is built from, so all pages look and behave the
//! same way: a header, groups (cards) of rows, and in each row a label (with
//! help on hover and a reset arrow once it differs from the default) and one
//! control.
//!
//! Which control a setting gets:
//! * on or off: [`switch_row`];
//! * two or three short choices: [`segments`]; more: [`choice`] (a menu);
//! * a size judged by eye (zoom, widths, heights): [`slider`]; a count or a
//!   duration: [`number`];
//! * an action: [`button`]; the one main action of a page: [`primary_button`];
//!   one that removes or resets something: [`danger_button`]. All are as tall.
//!
//! Help is one or two short sentences: what the setting does, and what to
//! know before changing it. A setting that can slow Magnetite or use more
//! memory says so in a [`row_warning`] under it while it is set that way.

use eframe::egui::{self, Color32, Response, RichText, Ui};

use super::SettingsTab;
use crate::icons::{self, Icon};
use crate::theme;

/// Width of menus, text fields and sliders, so controls line up.
pub(super) const CONTROL_W: f32 = 220.0;
/// The narrowest a control gets in a narrow window.
const MIN_CONTROL_W: f32 = 100.0;
/// Space between the label and control columns.
const GAP: f32 = 12.0;
/// Height of every row and button.
pub(super) const ROW_H: f32 = 28.0;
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

/// Width of the label column. Every group uses the same width, so controls
/// line up in one column on every page.
pub(super) fn label_column(ui: &Ui) -> f32 {
    (ui.available_width() * 0.48).clamp(120.0, 270.0)
}

/// Width for a menu, field or slider: [`CONTROL_W`], or what's left of the
/// row in a window too narrow for it, so nothing is cut off.
pub(super) fn control_w(ui: &Ui) -> f32 {
    CONTROL_W.min(ui.available_width()).max(MIN_CONTROL_W)
}

/// The page's name and what it is for.
pub(super) fn page_header(ui: &mut Ui, title: &str, about: &str) {
    ui.add_space(2.0);
    ui.label(RichText::new(title).font(theme::bold(20.0)));
    muted(ui, about);
    ui.add_space(2.0);
}

/// Wrapped secondary text.
pub(super) fn muted(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().weak_text_color())).wrap());
}

/// A paragraph under a group, for what concerns the whole group.
pub(super) fn notice(ui: &mut Ui, text: &str) {
    ui.add_space(2.0);
    ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().weak_text_color())).wrap());
}

/// A titled group of rows on a card.
pub(super) fn group(ui: &mut Ui, title: &str, rows: impl FnOnce(&mut Ui)) {
    group_about(ui, title, None, rows);
}

/// [`group`] with a line under its title saying what the rows have in common.
pub(super) fn group_about(ui: &mut Ui, title: &str, about: Option<&str>, rows: impl FnOnce(&mut Ui)) {
    group_title(ui, title, about);
    card(ui, |ui| {
        egui::Grid::new(("settings.group", title))
            .num_columns(2)
            .min_col_width(label_column(ui))
            .min_row_height(ROW_H)
            .spacing([GAP, 4.0])
            .show(ui, rows);
    });
}

/// A group's title, for a card that holds something other than rows.
pub(super) fn group_title(ui: &mut Ui, title: &str, about: Option<&str>) {
    ui.add_space(12.0);
    ui.label(RichText::new(title).font(theme::bold(14.0)));
    if let Some(about) = about {
        ui.add(egui::Label::new(RichText::new(about).small().color(ui.visuals().weak_text_color())).wrap());
    }
    ui.add_space(3.0);
}

/// The card every group sits on.
pub(super) fn card<R>(ui: &mut Ui, body: impl FnOnce(&mut Ui) -> R) -> R {
    let v = ui.visuals();
    let (fill, stroke) = if v.dark_mode {
        (Color32::from_rgb(43, 44, 49), Color32::from_rgb(56, 58, 64))
    } else {
        (v.faint_bg_color, Color32::from_rgb(222, 224, 230))
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0, stroke))
        .corner_radius(8)
        .inner_margin(egui::Margin { left: 12, right: 12, top: 6, bottom: 6 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        })
        .inner
}

/// One setting: its label (with `help` on hover and a reset arrow while it
/// differs from `default`) and the control `edit` adds.
pub(super) fn row<T: PartialEq>(
    ui: &mut Ui,
    label: &str,
    help: Option<&str>,
    value: &mut T,
    default: T,
    edit: impl FnOnce(&mut Ui, &mut T) -> Response,
) -> Response {
    let (caption, reset) = label_cell(ui, label, help, *value != default);
    if reset {
        *value = default;
    }
    let control = edit(ui, value).labelled_by(caption.id);
    #[cfg(test)]
    CONTROLS.with(|c| c.borrow_mut().push((label.to_owned(), control.rect, ui.clip_rect())));
    mark_found(ui, label, caption.rect.union(control.rect));
    ui.end_row();
    control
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
        let response = match blocked {
            Some(why) => response.on_disabled_hover_text(why),
            None => response,
        };
        match help {
            Some(help) => response.on_hover_text(help),
            None => response,
        }
    })
}

/// A row whose control is an action rather than a value (a button).
pub(super) fn action_row(ui: &mut Ui, label: &str, help: Option<&str>, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    let (caption, _) = label_cell(ui, label, help, false);
    let control = add(ui).labelled_by(caption.id);
    mark_found(ui, label, caption.rect.union(control.rect));
    ui.end_row();
    control
}

/// The label column of a row: the label, a help mark and the reset arrow.
/// Returns the label and whether the arrow was clicked.
fn label_cell(ui: &mut Ui, label: &str, help: Option<&str>, changed: bool) -> (Response, bool) {
    #[cfg(test)]
    DRAWN.with(|d| d.borrow_mut().push(label.to_owned()));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let caption = ui.add(egui::Label::new(label).wrap());
        let caption = match help.filter(|_| tooltips_on(ui)) {
            Some(help) => {
                help_mark(ui, help);
                caption.on_hover_text(help)
            }
            None => caption,
        };
        let reset = reset_arrow(ui, label, changed);
        (caption, reset)
    })
    .inner
}

/// Hover help is on (Settings > General > Tool tips).
fn tooltips_on(ui: &Ui) -> bool {
    ui.style().interaction.tooltip_delay.is_finite()
}

/// A small "?" in a circle that shows `help` on hover.
fn help_mark(ui: &mut Ui, help: &str) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let color = if response.hovered() { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
        ui.painter().circle_stroke(rect.center(), 6.0, egui::Stroke::new(1.0, color));
        ui.painter().text(rect.center() + egui::vec2(0.0, 0.5), egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(10.0), color);
    }
    response.on_hover_text(help);
}

/// The arrow that puts a setting back to its default. It holds its place
/// while hidden, so the controls beside it don't move.
pub(super) fn reset_arrow(ui: &mut Ui, label: &str, changed: bool) -> bool {
    let (_, rect) = ui.allocate_space(egui::vec2(22.0, 22.0));
    if !changed {
        return false;
    }
    let id = egui::Id::new(("settings.reset", label));
    let response = ui.interact(rect, id, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), format!("Reset {label}")));
    let active = response.hovered() || response.has_focus();
    let style = ui.style().interact(&response);
    if active {
        ui.painter().rect_filled(rect, 4, style.weak_bg_fill);
    }
    let tint = if active { style.fg_stroke.color } else { ui.visuals().weak_text_color() };
    let stroke = egui::Stroke::new(1.4, tint);
    let p = |x, y| rect.center() + egui::vec2(x, y);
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
        ui.label(format!("Restore the default for {label}"));
    })
    .clicked()
}

/// An on/off switch, tinted with the accent colour while on.
pub(super) fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let id = ui.next_auto_id();
    switch_with_id(ui, id, on, label)
}

/// Width of a switch.
pub(super) const SWITCH_W: f32 = 34.0;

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
        let v = ui.visuals();
        // The theme makes link colour the accent colour.
        let accent = v.hyperlink_color;
        let off = if v.dark_mode { Color32::from_gray(78) } else { Color32::from_gray(196) };
        let track = egui::lerp(egui::Rgba::from(off)..=egui::Rgba::from(accent), t);
        let track = Color32::from(track);
        let fill = if response.hovered() { track.gamma_multiply(1.1) } else { track };
        let radius = rect.height() / 2.0;
        ui.painter().rect_filled(rect, radius, fill);
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        ui.painter().circle_filled(egui::pos2(x, rect.center().y), radius - 2.5, Color32::WHITE);
        if response.has_focus() {
            ui.painter().rect_stroke(rect.expand(2.0), radius + 2.0, v.selection.stroke, egui::StrokeKind::Outside);
        }
    }
    #[cfg(test)]
    SWITCHES.with(|s| s.borrow_mut().push((label.to_owned(), rect)));
    response
}

/// A menu of choices, as wide as the other controls.
pub(super) fn choice<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[T], label: impl Fn(T) -> &'static str) -> Response {
    egui::ComboBox::from_id_salt(ui.next_auto_id())
        .width(control_w(ui))
        .selected_text(label(*value))
        .show_ui(ui, |ui| {
            for &option in options {
                ui.selectable_value(value, option, label(option));
            }
        })
        .response
}

/// Two to four short choices side by side: `(value, label, tooltip)`. In a
/// row too narrow for them side by side, the same choices in a menu.
pub(super) fn segments<T: Copy + PartialEq>(ui: &mut Ui, value: &mut T, options: &[(T, &str, &str)]) -> Response {
    if crate::widgets::segmented_width(ui, options.iter().map(|o| o.1)) > ui.available_width() {
        let current = options.iter().find(|o| o.0 == *value).map_or("", |o| o.1);
        return egui::ComboBox::from_id_salt(ui.next_auto_id())
            .width(control_w(ui))
            .selected_text(current)
            .show_ui(ui, |ui| {
                for &(option, label, tip) in options {
                    let response = ui.selectable_value(value, option, label);
                    if !tip.is_empty() {
                        response.on_hover_text(tip);
                    }
                }
            })
            .response;
    }
    let options: Vec<(T, &str, String)> = options.iter().map(|(v, l, t)| (*v, *l, (*t).to_owned())).collect();
    ui.horizontal(|ui| crate::widgets::segmented(ui, value, &options, false)).response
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
    ui.spacing_mut().slider_width = (control_w(ui) - 70.0).max(40.0);
    ui.add(egui::Slider::new(value, range).clamping(egui::SliderClamping::Edits).step_by(step).suffix(suffix))
}

/// A one-line text field, as wide as the other controls.
pub(super) fn text_field(ui: &mut Ui, value: &mut String, hint: &str) -> Response {
    ui.add(egui::TextEdit::singleline(value).desired_width(control_w(ui)).hint_text(hint))
}

/// A button for an action.
pub(super) fn button(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(egui::vec2(0.0, 26.0)))
}

/// The main action of a page, in the accent colour.
pub(super) fn primary_button(ui: &mut Ui, text: &str) -> Response {
    let accent = ui.visuals().hyperlink_color;
    let label = RichText::new(text).color(crate::widgets::contrast_text(accent));
    ui.add(egui::Button::new(label).fill(accent).min_size(egui::vec2(0.0, 26.0)))
}

/// An action that removes something or can't be taken back.
pub(super) fn danger_button(ui: &mut Ui, text: &str) -> Response {
    let red = if ui.visuals().dark_mode { Color32::from_rgb(196, 64, 56) } else { Color32::from_rgb(200, 40, 30) };
    ui.add(egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(red).min_size(egui::vec2(0.0, 26.0)))
}

/// Secondary text under the row above, in the control column.
pub(super) fn row_note(ui: &mut Ui, text: &str) {
    ui.label("");
    ui.add(egui::Label::new(RichText::new(text).small().color(ui.visuals().weak_text_color())).wrap());
    ui.end_row();
}

/// What the setting in the row above costs while it is set this way: it
/// can slow Magnetite down or use more memory, disk or power.
pub(super) fn row_warning(ui: &mut Ui, text: &str) {
    ui.label("");
    warning(ui, text);
    ui.end_row();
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
    let rect = egui::Rect::from_x_y_ranges(ui.max_rect().x_range(), rect.y_range()).expand2(egui::vec2(6.0, 2.0));
    if !scrolled {
        ui.scroll_to_rect(rect, Some(egui::Align::Center));
        ui.data_mut(|d| d.insert_temp(id, (wanted, since, true)));
        // Once more when the mark should go: no repaints in between.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(HIGHLIGHT_SECS - age + 0.05));
    }
    let accent = ui.visuals().hyperlink_color;
    ui.painter().rect_filled(rect, 6, accent.gamma_multiply(0.16));
    ui.painter().rect_stroke(rect, 6, egui::Stroke::new(1.0, accent.gamma_multiply(0.6)), egui::StrokeKind::Inside);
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
        // In the button's place, so the answer is where the question was asked.
        ui.horizontal_wrapped(|ui| {
            if danger_button(ui, "Restore defaults").clicked() {
                confirmed = true;
                ui.data_mut(|d| d.remove::<SettingsTab>(id));
            }
            if button(ui, "Cancel").clicked() {
                ui.data_mut(|d| d.remove::<SettingsTab>(id));
            }
            ui.label("Put every setting on this page back to its default?");
        });
    } else {
        let response = ui
            .add_enabled_ui(changed, |ui| button(ui, "Restore defaults\u{2026}"))
            .inner
            .on_hover_text("Put every setting on this page back to how Magnetite comes. Asks first.")
            .on_disabled_hover_text("Everything on this page has its default");
        if response.clicked() {
            ui.data_mut(|d| d.insert_temp(id, tab));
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
pub(super) fn order_list<T: crate::customize::LayoutItem>(
    ui: &mut Ui,
    salt: &str,
    rows: &[(T, bool)],
    movable: usize,
    name_of: impl Fn(T) -> &'static str,
    paint: impl Fn(&Ui, egui::Pos2, T, Color32),
) -> Option<ListEdit> {
    let mut edit = None;
    ui.push_id(salt, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let width = ui.available_width();
        for (i, (item, shown)) in rows.iter().enumerate() {
            ui.allocate_ui_with_layout(egui::vec2(width, ROW_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_min_size(egui::vec2(width, ROW_H));
                let mut on = *shown;
                let name = name_of(*item);
                let tip = if *shown { format!("{name} is shown") } else { format!("{name} is hidden") };
                let check = switch(ui, &mut on, name).on_hover_text(tip);
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                let color = if *shown { ui.visuals().text_color() } else { ui.visuals().weak_text_color() };
                paint(ui, rect.center(), *item, color);
                let label = ui.add(egui::Label::new(RichText::new(name).color(color)).sense(egui::Sense::click()));
                let check = check.labelled_by(label.id);
                if check.changed() || label.clicked() {
                    edit = Some(ListEdit::Toggle(i));
                }
                if i < movable {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let muted = ui.visuals().weak_text_color();
                        let down = ui.add_enabled_ui(i + 1 < movable, |ui| icons::small_button(ui, Icon::ArrowDown, muted, &format!("Move {name} down"))).inner;
                        let up = ui.add_enabled_ui(i > 0, |ui| icons::small_button(ui, Icon::ArrowUp, muted, &format!("Move {name} up"))).inner;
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
    edit
}

/// A change made in an [`order_list`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListEdit {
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
