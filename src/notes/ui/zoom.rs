//! The zoom of the note on screen: the control under it, pinching and the
//! scroll wheel, and what the zoom shortcuts do. It scales the note's page
//! alone ([`crate::notes::page`]); the interface has a zoom of its own.

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Response, RichText, Sense};

use super::Action;
use crate::icons::{self, Icon};
use crate::notes::page::{whole_percent, ZOOM};
use crate::shortcuts::Action as Shortcut;
use crate::state::AppState;
use crate::theme::Palette;

/// What the menu offers.
const LEVELS: [f32; 8] = [0.5, 0.75, 0.9, 1.0, 1.25, 1.5, 2.0, 3.0];
/// Pinching and scrolling move in steps, not smoothly: the text is laid out
/// again at each, and each size of a letter takes room in the glyph atlas.
const POINTER_STEPS: f32 = 20.0;
/// Under a page narrower than this only the percentage is shown.
const BUTTONS_MIN: f32 = 360.0;
/// Room for the widest percentage, so the buttons beside it never move.
const PERCENT_W: f32 = 38.0;

/// A pinch or scroll that may not have come as far as the next step.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pinch {
    /// The zoom it asks for, and the one shown for it.
    raw: f32,
    shown: f32,
}

/// The zoom one press of a key or button away: the next multiple of 10%.
fn stepped(zoom: f32, larger: bool) -> f32 {
    let tenths = zoom * 10.0;
    let next = if larger { (tenths + 0.01).floor() + 1.0 } else { (tenths - 0.01).ceil() - 1.0 };
    whole_percent(next / 10.0)
}

/// Where a pinch that asks for `raw` takes a note shown at `now`.
fn snapped(raw: f32, now: f32) -> f32 {
    let step = whole_percent((raw * POINTER_STEPS).round() / POINTER_STEPS);
    // From 93%, zooming out a little must not go up to 95%.
    if (raw > now && step > now) || (raw < now && step < now) { step } else { now }
}

/// Do what a zoom shortcut asks.
pub(crate) fn run(st: &mut AppState, action: Shortcut) {
    let now = st.note_look().zoom;
    st.set_note_zoom(match action {
        Shortcut::NoteZoomIn => stepped(now, true),
        Shortcut::NoteZoomOut => stepped(now, false),
        _ => 1.0,
    });
}

/// How much this frame's pinching, and scrolling with ⌘ (Ctrl), zooms.
///
/// egui has the same in `zoom_delta`, but it draws a turn of the wheel out
/// over several frames, each of which would lay the text out again, and
/// takes one notch for more than twice as much.
pub(crate) fn pointer_factor(ctx: &egui::Context) -> f32 {
    let (modifier, speed) = ctx.options(|o| (o.input_options.zoom_modifier, o.input_options.scroll_zoom_speed));
    ctx.input(|i| {
        if let Some(touch) = i.multi_touch() {
            return touch.zoom_delta;
        }
        let by = |event: &egui::Event| match event {
            egui::Event::Zoom(factor) => *factor,
            egui::Event::MouseWheel { unit, delta, modifiers, .. } if modifiers.matches_any(modifier) => {
                let speed = match unit {
                    egui::MouseWheelUnit::Point => speed,
                    // About 10% a notch.
                    egui::MouseWheelUnit::Line => 0.1,
                    egui::MouseWheelUnit::Page => 0.5,
                };
                ((delta.x + delta.y) * speed).exp()
            }
            _ => 1.0,
        };
        i.events.iter().map(by).product()
    })
}

/// Follow a pinch, or ⌘ (Ctrl) with the scroll wheel, over the text. Called
/// before the page is drawn, so all of it shows the new zoom at once.
pub(super) fn follow_pointer(ui: &egui::Ui, st: &mut AppState) {
    let factor = pointer_factor(ui.ctx());
    if factor == 1.0 {
        return;
    }
    let Some(area) = st.editor.area().filter(|_| st.settings.note_zoom_pointer && !st.dialog_open()) else { return };
    let Some(pointer) = ui.input(|i| i.pointer.hover_pos()).filter(|_| ui.rect_contains_pointer(area)) else { return };
    let now = st.note_look().zoom;
    let from = st.notes_ui.pinch.filter(|p| p.shown == now).map_or(now, |p| p.raw);
    let raw = (from * factor).clamp(*ZOOM.start(), *ZOOM.end());
    let shown = snapped(raw, now);
    st.notes_ui.pinch = Some(Pinch { raw, shown });
    if shown != now {
        st.editor.zoom_at(pointer.y);
        st.set_note_zoom(shown);
    }
}

/// The control at the right end of the footer (laid out right to left):
/// buttons for one step and, between them, the percentage, which opens a
/// menu. `row`: the footer's width. Returns where it and its menu are.
pub(super) fn control(ui: &mut egui::Ui, st: &AppState, pal: &Palette, row: f32, actions: &mut Vec<Action>) -> [Option<Rect>; 2] {
    let now = st.note_look().zoom;
    let buttons = row >= BUTTONS_MIN;
    let mut open = None;
    let laid_out = ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        if buttons && step_button(ui, pal, Icon::Plus, now < *ZOOM.end(), &st.keymap.tip("Zoom in", Shortcut::NoteZoomIn)) {
            actions.push(Action::Zoom(stepped(now, true)));
        }
        let shown = format!("{:.0}%", now * 100.0);
        let (at, color, percent) = part(ui, pal, PERCENT_W, true, &format!("Zoom, {shown}"));
        ui.painter().text(at, Align2::CENTER_CENTER, shown, egui::TextStyle::Small.resolve(ui.style()), color);
        let own = st.open_note.as_ref().is_some_and(|n| st.notes.marks.own(&n.rel).zoom.is_some());
        let whose = if own { "Zoom of this note" } else { "Zoom of your notes" };
        let percent = percent.on_hover_text(whose);
        let popup = egui::Popup::from_toggle_button_response(&percent)
            .width(132.0)
            // A click into the number is not the end of it.
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                if let Some(zoom) = menu(ui, now, whose) {
                    actions.push(Action::Zoom(zoom));
                }
            });
        open = popup.map(|p| p.response.rect);
        if buttons && step_button(ui, pal, Icon::Minus, now > *ZOOM.start(), &st.keymap.tip("Zoom out", Shortcut::NoteZoomOut)) {
            actions.push(Action::Zoom(stepped(now, false)));
        }
    });
    [Some(laid_out.response.rect), open]
}

fn step_button(ui: &mut egui::Ui, pal: &Palette, icon: Icon, enabled: bool, tip: &str) -> bool {
    let label = if icon == Icon::Plus { "Zoom in" } else { "Zoom out" };
    let (at, color, response) = part(ui, pal, 20.0, enabled, label);
    icons::paint_sized(ui.painter(), at, icon, color, 10.0);
    response.on_hover_text(tip).clicked()
}

/// A part of the control, as tall as the footer: where to draw what is on
/// it, in which colour, and its clicks.
fn part(ui: &mut egui::Ui, pal: &Palette, width: f32, enabled: bool, label: &str) -> (Pos2, Color32, Response) {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ui.max_rect().height()), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    let color = match enabled {
        true if response.hovered() || response.has_focus() => ui.visuals().text_color(),
        true => pal.muted,
        false => pal.muted.gamma_multiply(0.4),
    };
    (rect.center(), color, response)
}

/// The sizes to choose from, and a field to type any other.
fn menu(ui: &mut egui::Ui, now: f32, whose: &str) -> Option<f32> {
    let mut chosen = None;
    ui.label(RichText::new(whose).small().color(ui.visuals().weak_text_color()));
    for level in LEVELS {
        let label = format!("{:.0}%", level * 100.0);
        let button = egui::Button::selectable(level == now, label).min_size(egui::vec2(ui.available_width(), 0.0));
        if ui.add(button).clicked() {
            chosen = Some(level);
            ui.close();
        }
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Other");
        let id = ui.next_auto_id();
        ui.data_mut(|d| {
            // Zoomed by a key or the wheel while a number is typed: egui
            // would write the old one back when the field is left.
            if std::mem::replace(d.get_temp_mut_or(id, now), now) != now {
                d.remove_temp::<String>(id);
            }
        });
        let mut percent = (now * 100.0).round();
        let range = ZOOM.start() * 100.0..=ZOOM.end() * 100.0;
        // Typed digits count once the number is done: "1" of "150" is no zoom.
        let field = egui::DragValue::new(&mut percent).range(range).fixed_decimals(0).suffix("%").update_while_editing(false);
        if ui.add(crate::textbox::Number(field)).changed() {
            chosen = Some(whole_percent(percent / 100.0));
        }
    });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_goes_to_the_next_ten_percent() {
        let up = |z| stepped(z, true);
        let down = |z| stepped(z, false);
        assert_eq!([up(1.0), up(1.1), up(0.93), up(1.25), up(3.0)], [1.1, 1.2, 1.0, 1.3, 3.0]);
        assert_eq!([down(1.0), down(1.1), down(0.93), down(1.25), down(0.5)], [0.9, 1.0, 0.9, 1.2, 0.5]);
        // Every step up and back down lands on whole tens.
        let mut zoom = 0.5;
        let mut seen = vec![zoom];
        while zoom < 3.0 {
            zoom = up(zoom);
            seen.push(zoom);
        }
        assert_eq!(seen.len(), 26);
        while zoom > 0.5 {
            assert_eq!(seen.pop(), Some(zoom));
            zoom = down(zoom);
        }
    }

    #[test]
    fn a_pinch_moves_in_steps_the_way_it_goes() {
        assert_eq!(snapped(1.02, 1.0), 1.0);
        assert_eq!(snapped(1.03, 1.0), 1.05);
        assert_eq!(snapped(0.96, 1.0), 0.95);
        assert_eq!(snapped(0.929, 0.93), 0.93, "zooming out never zooms in");
        assert_eq!(snapped(0.92, 0.93), 0.9);
        assert_eq!(snapped(0.931, 0.93), 0.95);
    }
}
