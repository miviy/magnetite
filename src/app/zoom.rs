//! Brief, non-modal feedback for the zoom keys. The buttons use the same
//! actions as the keyboard, including a note's own zoom and its limits.

use eframe::egui::{self, Align2, Context, Id};
use std::time::Duration;

use crate::icons::{self, Icon};
use crate::shortcuts::Action::{self, *};
use crate::state::{AppState, Section};
use crate::theme;

const LINGER: f64 = 2.0;

#[derive(Clone, Copy)]
pub(super) struct Bar {
    // Don't let a control left over from one document change another.
    page: Option<Id>,
    until: f64,
}

fn page(st: &AppState) -> Option<Id> {
    if st.section != Section::Notes || st.notes_ui.graph_shown() {
        return None;
    }
    st.open_note.as_ref().map(|n| Id::new(&n.rel))
        .or_else(|| st.outside.as_ref().map(|d| Id::new(&d.path)))
}

/// Accumulate all window zoom presses before egui applies the change on
/// the next frame. Over the graph there is no page, so zoom the window.
pub(super) fn apply(ctx: &Context, st: &mut AppState, action: Action, window: &mut f32) -> Option<Bar> {
    let target = match action {
        NoteZoomIn | NoteZoomOut | NoteZoomReset => page(st),
        ZoomIn | ZoomOut | ZoomReset => None,
        _ => return None,
    };
    if target.is_some() {
        crate::notes::ui::zoom::run(st, action);
    } else {
        let step = match action {
            ZoomIn | NoteZoomIn => 0.1,
            ZoomOut | NoteZoomOut => -0.1,
            _ => 0.0,
        };
        *window = if step == 0.0 { 1.0 } else { ((*window + step).clamp(0.2, 5.0) * 10.0).round() / 10.0 };
    }
    Some(Bar { page: target, until: ctx.input(|i| i.time) + LINGER })
}

/// Controls float above the editor. Keep its caret through clicks on them,
/// just as the zoom buttons below the note do.
pub(super) fn under_pointer(ctx: &Context) -> bool {
    let pointer = ctx.input(|i| i.pointer.interact_pos());
    pointer.and_then(|p| ctx.layer_id_at(p)).is_some_and(|layer| layer.id == Id::new("zoom_bar"))
}

impl Bar {
    pub(super) fn show(mut self, ctx: &Context, st: &mut AppState, top: f32) -> Option<Self> {
        let now = ctx.input(|i| i.time);
        if st.dialog_open() || st.notes_ui.show_trash || egui::Popup::is_any_open(ctx)
            || self.page.is_some() && self.page != page(st) {
            return None;
        }
        let (name, value, range, [less, more, reset]) = if self.page.is_some() {
            ("Page", st.note_look().zoom, crate::notes::page::ZOOM, [NoteZoomOut, NoteZoomIn, NoteZoomReset])
        } else {
            ("App", ctx.zoom_factor(), 0.2..=5.0, [ZoomOut, ZoomIn, ZoomReset])
        };
        let edge = if self.page.is_some() { st.split.active_right_edge() } else { None };
        let offset = edge.map_or(0.0, |x| x - ctx.content_rect().right());
        let mut action = None;
        let area = egui::Area::new(Id::new("zoom_bar"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_TOP, egui::vec2(offset - 12.0, top + 8.0))
            .movable(false)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(6).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        // A small window at maximum zoom can be just 112pt
                        // wide. Keep a way back to 100% within reach.
                        if ctx.content_rect().width() < 208.0 {
                            let label = format!("{:.0}%", value * 100.0);
                            if ui.button(label).on_hover_text("Reset zoom to 100%").clicked() {
                                action = Some(reset);
                            }
                            return;
                        }
                        if ctx.content_rect().width() >= 264.0 {
                            ui.add_space(4.0);
                            ui.weak(name);
                        }
                        if ui.add_enabled_ui(value > *range.start(), |ui| icons::button(ui, Icon::Minus, false, "Zoom out")).inner.clicked() {
                            action = Some(less);
                        }
                        let label = egui::RichText::new(format!("{:.0}%", value * 100.0)).font(theme::bold(13.0));
                        ui.add_sized([42.0, icons::BUTTON_H], egui::Label::new(label));
                        if ui.add_enabled_ui(value < *range.end(), |ui| icons::button(ui, Icon::Plus, false, "Zoom in")).inner.clicked() {
                            action = Some(more);
                        }
                        if ui.button("Reset").on_hover_text("Reset zoom to 100%").clicked() {
                            action = Some(reset);
                        }
                    });
                });
            });
        if let Some(action) = action {
            let mut window = ctx.zoom_factor();
            apply(ctx, st, action, &mut window);
            if window != ctx.zoom_factor() {
                ctx.set_zoom_factor(window);
            }
            self.until = now + LINGER;
            ctx.request_repaint();
        } else if area.response.clicked_elsewhere() {
            return None;
        } else if area.response.contains_pointer() {
            self.until = now + LINGER;
        } else if now >= self.until {
            // Remove the area on the next paint, including when otherwise idle.
            ctx.request_repaint();
            return None;
        }
        ctx.request_repaint_after(Duration::from_secs_f64(self.until - now));
        Some(self)
    }
}
