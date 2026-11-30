//! Window chrome: the integrated title bar (default) or the system's standard one.
//!
//! * **macOS:** the content extends under a transparent title bar and the
//!   system's own close, minimize and zoom buttons sit at the left of the
//!   app's top bar, as in Apple's apps.
//! * **Windows and Linux:** the window is undecorated and the top bar draws
//!   minimize, maximize and close buttons at its right end. The window edges
//!   resize it.
//!
//! In both cases empty space in the top bar moves the window, and a
//! double-click there maximizes or restores it (on macOS it follows the
//! system's "double-click a window's title bar" choice). The window is built
//! once, so a change to the setting applies the next time Magnetite opens.

use eframe::egui::{self, pos2, vec2, Color32, CursorIcon, Rect, ResizeDirection, Sense, Stroke, ViewportCommand};

/// Configure a new window for the chosen title bar.
pub fn configure(builder: egui::ViewportBuilder, integrated: bool) -> egui::ViewportBuilder {
    if !integrated {
        return builder;
    }
    #[cfg(target_os = "macos")]
    {
        builder.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder.with_decorations(false)
    }
}

/// Height of the integrated top bar. On macOS it matches the system title bar
/// so the traffic lights sit centred in it.
pub const BAR_H: f32 = 32.0;

/// Room kept free at the left of the top bar for the macOS window buttons.
/// They hide in full screen, where the space is given back.
pub fn leading_inset(ctx: &egui::Context, integrated: bool) -> f32 {
    if !integrated || !cfg!(target_os = "macos") || ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
        0.0
    } else {
        72.0
    }
}

/// Make the top bar's empty space behave like a title bar: drag to move the
/// window, double-click to maximize or restore it. Call this before adding
/// the bar's widgets so they keep their own clicks.
pub fn title_bar_area(ui: &mut egui::Ui, integrated: bool) {
    if !integrated {
        return;
    }
    let rect = ui.max_rect();
    let response = ui.interact(rect, egui::Id::new("magnetite.title_bar"), Sense::click_and_drag());
    let ctx = ui.ctx();
    if response.double_clicked() {
        double_click_action(ctx);
    } else if response.drag_started_by(egui::PointerButton::Primary) {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
}

fn toggle_maximized(ctx: &egui::Context) {
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
}

#[cfg(target_os = "macos")]
fn double_click_action(ctx: &egui::Context) {
    // System Settings > Desktop & Dock > "Double-click a window's title bar to".
    // Read once; the answer rarely changes while the app runs.
    static ACTION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let action = ACTION.get_or_init(|| {
        std::process::Command::new("defaults")
            .args(["read", "-g", "AppleActionOnDoubleClick"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    });
    match action.as_str() {
        "Minimize" => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
        "None" => {}
        _ => toggle_maximized(ctx),
    }
}

#[cfg(not(target_os = "macos"))]
fn double_click_action(ctx: &egui::Context) {
    toggle_maximized(ctx);
}

/// Width taken by [`window_buttons`] (zero where the system draws them).
pub fn buttons_width(integrated: bool) -> f32 {
    if integrated && !cfg!(target_os = "macos") { 3.0 * BUTTON_W } else { 0.0 }
}

const BUTTON_W: f32 = 44.0;

/// Minimize, maximize/restore and close at the right end of the top bar, for
/// platforms where the integrated bar replaces the system's decorations. Add
/// them first in a right-to-left layout.
pub fn window_buttons(ui: &mut egui::Ui, integrated: bool) {
    if !integrated || cfg!(target_os = "macos") {
        return;
    }
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    ui.spacing_mut().item_spacing.x = 0.0;
    for kind in [Button::Close, Button::Maximize, Button::Minimize] {
        let h = ui.available_height().max(BAR_H - 8.0);
        let (rect, response) = ui.allocate_exact_size(vec2(BUTTON_W, h), Sense::click());
        let tip = match kind {
            Button::Close => "Close",
            Button::Maximize if maximized => "Restore",
            Button::Maximize => "Maximize",
            Button::Minimize => "Minimize",
        };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
        let hot = response.hovered() || response.has_focus();
        let visuals = ui.visuals();
        let mut fg = visuals.text_color();
        if hot {
            let fill = if kind == Button::Close { Color32::from_rgb(196, 43, 28) } else { visuals.widgets.hovered.weak_bg_fill };
            if kind == Button::Close {
                fg = Color32::WHITE;
            }
            ui.painter().rect_filled(rect, 0.0, fill);
        }
        paint_button(ui.painter(), rect.center(), kind, maximized, fg);
        if response.on_hover_text(tip).clicked() {
            match kind {
                Button::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
                Button::Maximize => ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized)),
                Button::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    Minimize,
    Maximize,
    Close,
}

fn paint_button(painter: &egui::Painter, c: egui::Pos2, kind: Button, maximized: bool, color: Color32) {
    let stroke = Stroke::new(1.0, color);
    let s = 5.0;
    match kind {
        Button::Minimize => {
            painter.line_segment([pos2(c.x - s, c.y), pos2(c.x + s, c.y)], stroke);
        }
        Button::Maximize if maximized => {
            // Two overlapping windows: restore.
            let front = Rect::from_center_size(c + vec2(-1.0, 1.0), vec2(8.0, 8.0));
            painter.rect_stroke(front, 1.0, stroke, egui::StrokeKind::Inside);
            painter.line_segment([pos2(front.left() + 2.0, front.top() - 2.0), pos2(front.right() + 2.0, front.top() - 2.0)], stroke);
            painter.line_segment([pos2(front.right() + 2.0, front.top() - 2.0), pos2(front.right() + 2.0, front.bottom() - 2.0)], stroke);
        }
        Button::Maximize => {
            painter.rect_stroke(Rect::from_center_size(c, vec2(10.0, 10.0)), 1.0, stroke, egui::StrokeKind::Inside);
        }
        Button::Close => {
            painter.line_segment([c + vec2(-s, -s), c + vec2(s, s)], stroke);
            painter.line_segment([c + vec2(-s, s), c + vec2(s, -s)], stroke);
        }
    }
}

/// On undecorated windows (Windows, Linux), let the pointer resize the window
/// from its edges and corners. Call once per frame before drawing panels.
pub fn resize_edges(ctx: &egui::Context, integrated: bool) {
    if !integrated || cfg!(target_os = "macos") {
        return;
    }
    let (maximized, fullscreen) = ctx.input(|i| (i.viewport().maximized.unwrap_or(false), i.viewport().fullscreen.unwrap_or(false)));
    if maximized || fullscreen {
        return;
    }
    let Some(pointer) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let Some(direction) = edge_at(ctx.content_rect(), pointer, 5.0) else { return };
    ctx.set_cursor_icon(match direction {
        ResizeDirection::North | ResizeDirection::South => CursorIcon::ResizeVertical,
        ResizeDirection::East | ResizeDirection::West => CursorIcon::ResizeHorizontal,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::ResizeNwSe,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::ResizeNeSw,
    });
    if ctx.input(|i| i.pointer.primary_pressed()) {
        ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
    }
}

/// Which window edge or corner `p` is on, within `margin` points of `rect`'s border.
fn edge_at(rect: Rect, p: egui::Pos2, margin: f32) -> Option<ResizeDirection> {
    if !rect.expand(1.0).contains(p) {
        return None;
    }
    let corner = margin * 3.0;
    let left = p.x - rect.left() <= margin;
    let right = rect.right() - p.x <= margin;
    let top = p.y - rect.top() <= margin;
    let bottom = rect.bottom() - p.y <= margin;
    let near_left = p.x - rect.left() <= corner;
    let near_right = rect.right() - p.x <= corner;
    let near_top = p.y - rect.top() <= corner;
    let near_bottom = rect.bottom() - p.y <= corner;
    Some(match () {
        _ if (top && near_left) || (left && near_top) => ResizeDirection::NorthWest,
        _ if (top && near_right) || (right && near_top) => ResizeDirection::NorthEast,
        _ if (bottom && near_left) || (left && near_bottom) => ResizeDirection::SouthWest,
        _ if (bottom && near_right) || (right && near_bottom) => ResizeDirection::SouthEast,
        _ if top => ResizeDirection::North,
        _ if bottom => ResizeDirection::South,
        _ if left => ResizeDirection::West,
        _ if right => ResizeDirection::East,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edges_and_corners_resize_in_the_right_direction() {
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        assert_eq!(edge_at(r, pos2(400.0, 300.0), 5.0), None);
        assert_eq!(edge_at(r, pos2(400.0, 2.0), 5.0), Some(ResizeDirection::North));
        assert_eq!(edge_at(r, pos2(400.0, 598.0), 5.0), Some(ResizeDirection::South));
        assert_eq!(edge_at(r, pos2(1.0, 300.0), 5.0), Some(ResizeDirection::West));
        assert_eq!(edge_at(r, pos2(799.0, 300.0), 5.0), Some(ResizeDirection::East));
        assert_eq!(edge_at(r, pos2(2.0, 10.0), 5.0), Some(ResizeDirection::NorthWest));
        assert_eq!(edge_at(r, pos2(790.0, 1.0), 5.0), Some(ResizeDirection::NorthEast));
        assert_eq!(edge_at(r, pos2(3.0, 595.0), 5.0), Some(ResizeDirection::SouthWest));
        assert_eq!(edge_at(r, pos2(798.0, 590.0), 5.0), Some(ResizeDirection::SouthEast));
        assert_eq!(edge_at(r, pos2(900.0, 300.0), 5.0), None);
    }
}
