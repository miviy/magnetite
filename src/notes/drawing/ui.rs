//! The drawing canvas: a window over the app with the tools, the paper and
//! what is drawn on it.
//!
//! What is drawn is one texture with the picture's own pixels. Only the
//! part a stroke changes is drawn and sent to the graphics card again, and
//! nothing repaints while nobody draws.

use std::sync::Arc;

use eframe::egui::{
    self, containers::menu::MenuConfig, pos2, vec2, Align, Color32, CursorIcon, Event, EventFilter, FontId, Key, Layout, Modifiers, PointerButton, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2,
};

use super::board::{text_item, Board, Handle, Pointer, Style, Tool};
use super::raster::{pattern_color, pattern_marks, scale_for, Layer, Letters};
use super::session::{sharpness, Session, Target};
use super::{Drawing, Dash, Form, Item, Paper, Pattern, Rgba, Shape, MAX_SIDE, MIN_SIDE, TEXT_SIZE, WIDTH};
use crate::icons::{self, Icon};
use crate::model::{DrawingSettings, DrawingTool, DRAWING_CANVASES, DRAWING_COLORS, DRAWING_PAPERS, DRAWING_SMOOTHING};
use crate::state::AppState;
use crate::theme::{self, Palette};

const ZOOM: std::ops::RangeInclusive<f32> = 0.1..=8.0;
/// Widest the eraser gets, in points.
const ERASER: std::ops::RangeInclusive<f32> = 4.0..=80.0;
/// Space around the canvas when all of it is shown.
const AROUND: f32 = 16.0;
/// Largest letters the text box shows; what is written has its own size.
const TYPED_MAX: f32 = 200.0;
/// The clipboard's text for copied items without any.
const COPIED: &str = "[drawing]";

const TOOLS: [(Tool, Icon, &str); 12] = [
    (Tool::Select, Icon::Pointer, "Select and move (V)"),
    (Tool::Pen, Icon::Drawing, "Pen (P)"),
    (Tool::Highlighter, Icon::Highlighter, "Highlighter (H)"),
    (Tool::Eraser, Icon::Eraser, "Eraser (E)"),
    (Tool::Line, Icon::Line, "Line (L)"),
    (Tool::Arrow, Icon::Arrow, "Arrow (A)"),
    (Tool::Form(Form::Rect), Icon::Square, "Rectangle (R)"),
    (Tool::Form(Form::Round), Icon::RoundSquare, "Rounded rectangle"),
    (Tool::Form(Form::Ellipse), Icon::Circle, "Ellipse (O)"),
    (Tool::Form(Form::Triangle), Icon::Triangle, "Triangle"),
    (Tool::Form(Form::Diamond), Icon::Diamond, "Diamond"),
    (Tool::Text, Icon::Font, "Text (T)"),
];

/// Text being written on the canvas.
struct Typing {
    /// The item it changes, hidden meanwhile.
    index: Option<usize>,
    at: Pos2,
    size: f32,
    color: Rgba,
    text: String,
    /// It just began, and takes the keyboard.
    fresh: bool,
}

pub struct Canvas {
    pub board: Board,
    /// Lent to the thread that saves.
    pub layer: Option<Layer>,
    /// The canvas `layer` was made for.
    size: Vec2,
    letters: Letters,
    texture: Option<TextureHandle>,
    tool: Tool,
    /// Screen points for each point of the canvas; `None` shows all of it.
    zoom: Option<f32>,
    /// The canvas's middle, from the middle of the room for it.
    pan: Vec2,
    panning: bool,
    typing: Option<Typing>,
    /// Drawn again besides what the board says.
    stale: Rect,
    /// How hard a pen or finger presses, from a device that tells.
    force: Option<f32>,
    /// Copied items, and the clipboard's text that stands for them.
    copied: Option<(String, Vec<Arc<Item>>)>,
}

/// Where the canvas is on the screen.
#[derive(Clone, Copy)]
struct View {
    paper: Rect,
    zoom: f32,
}

impl View {
    fn to_canvas(self, p: Pos2) -> Pos2 {
        ((p - self.paper.min) / self.zoom).to_pos2()
    }

    fn to_screen(self, p: Pos2) -> Pos2 {
        self.paper.min + p.to_vec2() * self.zoom
    }

    fn rect(self, r: Rect) -> Rect {
        Rect::from_min_max(self.to_screen(r.min), self.to_screen(r.max))
    }
}

impl Canvas {
    pub fn new(board: Board, layer: Layer, letters: Letters) -> Self {
        let size = board.drawing().size;
        Self {
            board,
            layer: Some(layer),
            size,
            letters,
            texture: None,
            tool: Tool::Pen,
            zoom: None,
            pan: Vec2::ZERO,
            panning: false,
            typing: None,
            stale: Rect::NOTHING,
            force: None,
            copied: None,
        }
    }

    /// The text being written, if it says something its item doesn't.
    fn written(&self) -> Option<&Typing> {
        let t = self.typing.as_ref()?;
        let same = match t.index.and_then(|i| self.board.drawing().items.get(i)) {
            Some(was) => was.color == t.color && matches!(&was.shape, Shape::Text { size, text, .. } if *size == t.size && *text == t.text),
            None => t.text.trim().is_empty(),
        };
        (!same).then_some(t)
    }

    /// Two numbers that change with the drawing: its own, and one for text
    /// still being written.
    pub fn revision(&self) -> (u64, u64) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let text = self.written().map_or(0, |t| {
            let mut h = DefaultHasher::new();
            (t.index, &t.text, t.size.to_bits(), t.color.0).hash(&mut h);
            h.finish()
        });
        (self.board.changes(), text)
    }

    /// The drawing as it is now, with the text still being written.
    pub fn snapshot(&self) -> Drawing {
        let mut drawing = self.board.drawing().clone();
        if let Some(t) = self.written() {
            let item = text_item(t.at, t.size, t.text.clone(), t.color, Vec2::ZERO);
            if drawing.takes(t.index, [&item]) {
                match t.index {
                    Some(i) if t.text.trim().is_empty() => drop(drawing.items.remove(i)),
                    Some(i) => drawing.items[i] = item.into(),
                    None => drawing.items.push(item.into()),
                }
            }
        }
        drawing
    }

    /// End what is being drawn or written, with its pixels up to date.
    pub fn settle(&mut self, ctx: &egui::Context, s: &DrawingSettings) {
        self.board.cancel();
        self.finish_text();
        self.refresh(ctx, s);
    }

    /// Draw again what changed.
    fn refresh(&mut self, ctx: &egui::Context, s: &DrawingSettings) {
        let size = self.board.drawing().size;
        let dirty = self.board.take_dirty().into_iter().fold(std::mem::replace(&mut self.stale, Rect::NOTHING), Rect::union);
        let whole = self.layer.is_none() || self.size != size;
        if whole {
            let max_side = ctx.input(|i| i.max_texture_side);
            self.layer = Some(Layer::new(size, scale_for(size, sharpness(s), max_side)));
            self.size = size;
        }
        let Some(layer) = self.layer.as_mut() else { return };
        let area = layer.area(if whole { Rect::from_min_size(Pos2::ZERO, size) } else { dirty });
        if area.width() > 0 && area.height() > 0 {
            let hidden = self.typing.as_ref().and_then(|t| t.index);
            let items = self.board.shown().enumerate().filter(|(i, _)| Some(*i) != hidden).map(|(_, item)| item);
            layer.draw(items, area, &mut self.letters, None);
        } else if self.texture.is_some() {
            return;
        }
        match &mut self.texture {
            Some(texture) if texture.size() == [layer.width, layer.height] => {
                if area.width() > 0 && area.height() > 0 {
                    texture.set_partial([area.x0, area.y0], layer.image(area), TextureOptions::LINEAR);
                }
            }
            texture => {
                let all = layer.area(Rect::from_min_size(Pos2::ZERO, size));
                *texture = Some(ctx.load_texture("drawing", layer.image(all), TextureOptions::LINEAR));
            }
        }
    }

    fn pick(&mut self, tool: Tool) {
        self.finish_text();
        self.board.cancel();
        if tool != Tool::Select {
            self.board.select_none();
        }
        self.tool = tool;
    }

    // ------------------------------------------------------------------
    // Text
    // ------------------------------------------------------------------

    fn write_at(&mut self, at: Pos2, index: Option<usize>, style: &Style) {
        self.finish_text();
        let there = index.and_then(|i| self.board.drawing().items.get(i));
        let typing = match there.map(|i| (&i.shape, i.color)) {
            Some((Shape::Text { at, size, text, .. }, color)) => {
                Typing { index, at: *at, size: *size, color, text: text.clone(), fresh: true }
            }
            // The first line's middle is where the pointer was.
            _ => Typing { index: None, at: at - vec2(0.0, style.width * 0.6), size: style.width, color: style.color, text: String::new(), fresh: true },
        };
        if let Some(item) = there {
            self.stale = self.stale.union(item.bounds());
        }
        self.board.select_none();
        self.typing = Some(typing);
    }

    fn finish_text(&mut self) {
        let Some(t) = self.typing.take() else { return };
        if let Some(item) = t.index.and_then(|i| self.board.drawing().items.get(i)) {
            self.stale = self.stale.union(item.bounds());
        }
        let extent = self.letters.measure(&t.text, t.size);
        self.board.write(t.index, text_item(t.at, t.size, t.text, t.color, extent));
    }

    // ------------------------------------------------------------------
    // The canvas
    // ------------------------------------------------------------------

    fn view(&mut self, room: Rect) -> View {
        let size = self.board.drawing().size;
        let fit = (room.shrink(AROUND).size() / size).min_elem().clamp(*ZOOM.start(), 2.0);
        let zoom = self.zoom.unwrap_or(fit);
        // Some of it always stays in sight.
        let reach = ((size * zoom + room.size()) / 2.0 - Vec2::splat(40.0)).max(Vec2::ZERO);
        self.pan = if self.zoom.is_none() { Vec2::ZERO } else { self.pan.clamp(-reach, reach) };
        View { paper: Rect::from_center_size(room.center() + self.pan, size * zoom), zoom }
    }

    /// Zoom by `by`, with the point under `around` staying there.
    fn zoom_by(&mut self, room: Rect, view: View, by: f32, around: Pos2) {
        let zoom = (view.zoom * by).clamp(*ZOOM.start(), *ZOOM.end());
        let from = around - room.center();
        self.pan = from - (from - self.pan) * (zoom / view.zoom);
        self.zoom = Some(zoom);
    }

    /// The canvas in the rest of `ui`. `popup`: a menu was open, so a press
    /// only closes it.
    fn show(&mut self, ui: &mut egui::Ui, s: &DrawingSettings, pal: &Palette, popup: bool) {
        let (room, response) = ui.allocate_exact_size(ui.available_size().max(Vec2::splat(40.0)), Sense::drag());
        let view = self.view(room);
        let style = self.style(s);
        if ui.is_enabled() {
            self.pointer(ui, &response, room, view, &style, popup);
            // While it saves, its pixels are lent to the thread that does.
            self.refresh(ui.ctx(), s);
        }
        let view = self.view(room);

        let painter = ui.painter_at(room);
        let colors = theme::current(ui);
        painter.rect_filled(room, theme::radius(), theme::mix(colors.base, colors.border, 0.35));
        let paper = self.board.drawing().paper;
        painter.rect_filled(view.paper, 0, colors.base);
        painter.rect_filled(view.paper, 0, paper.color.color());
        if view.zoom * Pattern::STEP >= 5.0 {
            let color = pattern_color(paper.color).color();
            let sheet = painter.with_clip_rect(room.intersect(view.paper));
            let marks = pattern_marks(paper.pattern, self.board.drawing().size).map(|(a, b)| (view.to_screen(a), view.to_screen(b)));
            for (a, b) in marks.filter(|(a, b)| Rect::from_two_pos(*a, *b).expand(2.0).intersects(room)) {
                if a == b {
                    sheet.circle_filled(a, view.zoom, color);
                } else {
                    sheet.line_segment([a, b], Stroke::new(view.zoom, color));
                }
            }
        }
        if let Some(texture) = &self.texture {
            painter.image(texture.id(), view.paper, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        painter.rect_stroke(view.paper, 0, Stroke::new(1.0, pal.border), StrokeKind::Outside);
        self.paint_selection(&painter, view, pal);
        self.text_box(ui, room, view);
        if let Some(at) = response.hover_pos().filter(|_| ui.is_enabled()) {
            self.cursor(ui, &painter, view, &style, at);
        }
    }

    fn paint_selection(&self, painter: &egui::Painter, view: View, pal: &Palette) {
        let line = Stroke::new(1.0, pal.accent);
        if let Some(frame) = self.board.frame() {
            painter.rect_stroke(view.rect(frame).expand(1.0), 0, line, StrokeKind::Outside);
        }
        for (_, at) in self.board.handles() {
            let handle = Rect::from_center_size(view.to_screen(at), Vec2::splat(8.0));
            painter.rect(handle, 2, Color32::WHITE, Stroke::new(1.5, pal.accent), StrokeKind::Middle);
        }
        if let Some(area) = self.board.marquee() {
            painter.rect(view.rect(area), 0, pal.accent.gamma_multiply(0.12), line, StrokeKind::Middle);
        }
    }

    fn cursor(&self, ui: &egui::Ui, painter: &egui::Painter, view: View, style: &Style, at: Pos2) {
        let space = self.typing.is_none() && ui.input(|i| i.key_down(Key::Space));
        let p = view.to_canvas(at);
        let icon = match self.tool {
            _ if self.panning => CursorIcon::Grabbing,
            _ if space => CursorIcon::Grab,
            Tool::Text => CursorIcon::Text,
            Tool::Select => match self.board.handle_at(p, 9.0 / view.zoom) {
                Some(Handle::Side(side)) if side.x == 0.0 => CursorIcon::ResizeVertical,
                Some(Handle::Side(side)) if side.y == 0.0 => CursorIcon::ResizeHorizontal,
                Some(Handle::Side(side)) if side.x == side.y => CursorIcon::ResizeNwSe,
                Some(Handle::Side(_)) => CursorIcon::ResizeNeSw,
                Some(_) => CursorIcon::Crosshair,
                None if self.board.item_at(p, 6.0 / view.zoom).is_some() => CursorIcon::Move,
                None => CursorIcon::Default,
            },
            Tool::Eraser | Tool::Highlighter => {
                // How much it covers.
                let radius = style.width / 2.0 * view.zoom;
                painter.circle_stroke(at, radius, Stroke::new(2.0, Color32::from_white_alpha(160)));
                painter.circle_stroke(at, radius, Stroke::new(1.0, Color32::from_black_alpha(180)));
                if radius > 6.0 { CursorIcon::None } else { CursorIcon::Crosshair }
            }
            _ => CursorIcon::Crosshair,
        };
        ui.ctx().set_cursor_icon(icon);
    }

    fn pointer(&mut self, ui: &egui::Ui, response: &egui::Response, room: Rect, view: View, style: &Style, popup: bool) {
        let ctx = ui.ctx();
        let over = response.contains_pointer();
        if over {
            let (scroll, zoom, at) = ctx.input(|i| (i.smooth_scroll_delta(), i.zoom_delta(), i.pointer.hover_pos()));
            if zoom != 1.0 {
                self.zoom_by(room, view, zoom, at.unwrap_or(room.center()));
            } else if scroll != Vec2::ZERO {
                self.zoom = Some(view.zoom);
                self.pan += scroll;
            }
        }
        let (events, held, space, now, took) = ctx.input(|i| {
            // Taken only when one of them is about the pointer.
            let mine = |e: &&Event| matches!(e, Event::PointerButton { .. } | Event::PointerMoved(_) | Event::Touch { .. } | Event::PointerGone);
            let events: Vec<Event> = i.events.iter().filter(mine).cloned().collect();
            (events, i.modifiers, i.key_down(Key::Space), i.time, f64::from(i.unstable_dt.min(0.05)))
        });
        // Two fingers move the paper; they don't draw.
        if let Some(touch) = ctx.input(|i| i.multi_touch()) {
            self.board.cancel();
            self.zoom = Some(self.zoom.unwrap_or(view.zoom));
            self.pan += touch.translation_delta;
            return;
        }
        let moves = events.iter().filter(|e| matches!(e, Event::PointerMoved(_))).count().max(1) as f64;
        let mut moved = 0.0;
        let pointer = |at: Pos2, press: Option<f32>, moved: f64| Pointer {
            at: view.to_canvas(at),
            press,
            // The moves of a frame happened during it, not at once.
            time: now - took * (1.0 - moved / moves),
            even: held.shift,
            center: held.alt,
            pixel: 1.0 / view.zoom,
        };
        let mut last = None;
        for event in events {
            match event {
                Event::Touch { force, phase, .. } => {
                    self.force = force.filter(|_| matches!(phase, egui::TouchPhase::Start | egui::TouchPhase::Move));
                }
                Event::PointerButton { pos, button, pressed: true, .. } if over && !popup && room.contains(pos) => {
                    let pans = button == PointerButton::Middle || (button == PointerButton::Primary && space && self.typing.is_none());
                    if pans {
                        self.panning = true;
                        self.zoom = Some(view.zoom);
                    } else if button == PointerButton::Primary && !self.panning {
                        self.press(ctx, style, pointer(pos, self.force, moved));
                    }
                    last = Some(pos);
                }
                Event::PointerMoved(pos) => {
                    moved += 1.0;
                    if self.panning {
                        self.pan += pos - last.unwrap_or(pos - ctx.input(|i| i.pointer.delta()));
                    } else if self.board.dragging() {
                        self.board.drag(style, pointer(pos, self.force, moved));
                    }
                    last = Some(pos);
                }
                Event::PointerButton { pos, button, pressed: false, .. } => {
                    if self.panning {
                        self.panning = false;
                    } else if button == PointerButton::Primary && self.board.dragging() {
                        self.board.release(pointer(pos, self.force, moved));
                    }
                }
                _ => {}
            }
        }
        // The button went up where the window couldn't see it.
        if ctx.input(|i| !i.pointer.any_down()) {
            self.panning = false;
            if self.board.dragging() {
                let at = ctx.input(|i| i.pointer.latest_pos()).unwrap_or(room.center());
                self.board.release(pointer(at, None, moves));
            }
        }
    }

    fn press(&mut self, ctx: &egui::Context, style: &Style, p: Pointer) {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        let was_typing = self.typing.is_some();
        self.finish_text();
        let twice = ctx.input(|i| i.pointer.button_double_clicked(PointerButton::Primary) || i.pointer.button_triple_clicked(PointerButton::Primary));
        let text = || {
            let at = self.board.item_at(p.at, 4.0 * p.pixel)?;
            matches!(self.board.drawing().items.get(at)?.shape, Shape::Text { .. }).then_some(at)
        };
        match self.tool {
            Tool::Text => match text() {
                Some(i) => self.write_at(p.at, Some(i), style),
                // A click beside the text being written only ends it.
                None if was_typing => {}
                None => self.write_at(p.at, None, style),
            },
            Tool::Select if twice || self.clicked_again(ctx, p) => match text() {
                Some(i) => self.write_at(p.at, Some(i), style),
                None => self.board.press(self.tool, style, p),
            },
            tool => self.board.press(tool, style, p),
        }
    }

    /// The second press of a double click, seen before its release.
    fn clicked_again(&self, ctx: &egui::Context, p: Pointer) -> bool {
        let id = egui::Id::new("drawing_last_press");
        let last: Option<(f64, Pos2)> = ctx.data(|d| d.get_temp(id));
        ctx.data_mut(|d| d.insert_temp(id, (p.time, p.at)));
        last.is_some_and(|(time, at)| p.time - time < 0.35 && at.distance(p.at) < 6.0 * p.pixel)
    }

    fn text_box(&mut self, ui: &mut egui::Ui, room: Rect, view: View) {
        let Some(t) = self.typing.as_mut() else { return };
        let font = FontId::new((t.size * view.zoom).min(TYPED_MAX), theme::note_family());
        let at = view.to_screen(t.at);
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(at, vec2(4000.0, 4000.0))).layout(Layout::top_down(Align::Min)));
        child.shrink_clip_rect(room);
        let id = egui::Id::new("drawing_text");
        // Colours of the paper, not of the app: the text is on the paper.
        child.visuals_mut().text_cursor.stroke = Stroke::new(1.5, t.color.opacity(255).color());
        let out = egui::TextEdit::multiline(&mut t.text)
            .id(id)
            .font(font)
            .text_color(t.color.color())
            .frame(egui::Frame::NONE)
            .margin(0)
            .desired_rows(1)
            .desired_width(f32::INFINITY)
            .char_limit(10_000)
            .show(&mut child);
        let used = out.galley.rect.size().max(vec2(8.0, 0.0));
        let line = Stroke::new(1.0, theme::current(ui).accent.gamma_multiply(0.7));
        ui.painter_at(room).rect_stroke(Rect::from_min_size(at, used).expand(3.0), 2, line, StrokeKind::Outside);
        if std::mem::take(&mut t.fresh) {
            ui.ctx().memory_mut(|m| m.request_focus(id));
        }
    }

    // ------------------------------------------------------------------
    // The keyboard
    // ------------------------------------------------------------------

    fn keys(&mut self, ctx: &egui::Context, s: &mut DrawingSettings, room: Rect) {
        if self.typing.is_some() || ctx.text_edit_focused() {
            return;
        }
        let hit = |modifiers: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        let command = Modifiers::COMMAND;
        if hit(command | Modifiers::SHIFT, Key::Z) || hit(command, Key::Y) {
            self.board.redo();
        } else if hit(command, Key::Z) {
            self.board.undo();
        }
        if hit(command, Key::A) {
            self.pick(Tool::Select);
            self.board.select_all();
        }
        if hit(command, Key::D) {
            self.board.paste(&self.board.copied());
        }
        if hit(Modifiers::NONE, Key::Delete) || hit(Modifiers::NONE, Key::Backspace) {
            self.board.delete();
        }
        // An arrow on a slider moves the slider.
        if ctx.memory(|m| m.focused()).is_none() {
            for (key, by) in [(Key::ArrowLeft, vec2(-1.0, 0.0)), (Key::ArrowRight, vec2(1.0, 0.0)), (Key::ArrowUp, vec2(0.0, -1.0)), (Key::ArrowDown, vec2(0.0, 1.0))] {
                if hit(Modifiers::SHIFT, key) {
                    self.board.nudge(by * 10.0);
                } else if hit(Modifiers::NONE, key) {
                    self.board.nudge(by);
                }
            }
        }
        let tools = [
            (Key::V, Tool::Select),
            (Key::P, Tool::Pen),
            (Key::H, Tool::Highlighter),
            (Key::E, Tool::Eraser),
            (Key::L, Tool::Line),
            (Key::A, Tool::Arrow),
            (Key::R, Tool::Form(Form::Rect)),
            (Key::O, Tool::Form(Form::Ellipse)),
            (Key::T, Tool::Text),
        ];
        for (key, tool) in tools {
            // Taken only without Cmd, Ctrl or Alt.
            if ctx.input_mut(|i| i.modifiers.is_none() && i.consume_key(Modifiers::NONE, key)) {
                self.pick(tool);
                // The letter isn't also the first one written.
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Text(_))));
            }
        }
        let hit = |key: Key| ctx.input_mut(|i| i.modifiers.is_none() && i.consume_key(Modifiers::NONE, key));
        if hit(Key::Num0) {
            self.zoom = None;
        }
        let thinner = hit(Key::OpenBracket);
        if thinner || hit(Key::CloseBracket) {
            let mut look = self.look(s);
            let step = (look.width * 0.2).max(1.0).round();
            let was = look;
            look.width += if thinner { -step } else { step };
            self.set_look(s, was, look);
        }
        let events = ctx.input(|i| i.events.iter().filter(|e| matches!(e, Event::Copy | Event::Cut | Event::Paste(_))).cloned().collect::<Vec<_>>());
        for event in events {
            match event {
                Event::Paste(text) => match &self.copied {
                    Some((stands, items)) if *stands == text => {
                        let items = items.clone();
                        self.pick(Tool::Select);
                        self.board.paste(&items);
                    }
                    // Text from elsewhere becomes text here.
                    _ if text != COPIED => {
                        let size = tool_width(&s.text, 20.0, TEXT_SIZE);
                        let text: String = text.replace("\r\n", "\n").chars().filter(|c| *c == '\n' || !c.is_control()).take(10_000).collect();
                        let extent = self.letters.measure(&text, size);
                        let view = self.view(room);
                        let at = ctx.input(|i| i.pointer.hover_pos()).filter(|p| room.contains(*p) && view.paper.contains(*p));
                        let at = at.map_or(Pos2::ZERO + self.board.drawing().size / 4.0, |p| view.to_canvas(p));
                        let color = Rgba::parse(&s.text.color).unwrap_or(Rgba::BLACK);
                        self.board.write(None, text_item(at, size, text, color, extent));
                    }
                    _ => {}
                },
                cut_or_copy => {
                    let items = self.board.copied();
                    if items.is_empty() {
                        continue;
                    }
                    let texts: Vec<&str> = items.iter().filter_map(|i| if let Shape::Text { text, .. } = &i.shape { Some(text.as_str()) } else { None }).collect();
                    let stands = if texts.is_empty() { COPIED.to_owned() } else { texts.join("\n") };
                    ctx.copy_text(stands.clone());
                    self.copied = Some((stands, items));
                    if matches!(cut_or_copy, Event::Cut) {
                        self.board.delete();
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // How the tools draw
    // ------------------------------------------------------------------

    fn style(&self, s: &DrawingSettings) -> Style {
        let look = tool_look(s, self.tool);
        Style {
            color: look.color,
            width: look.width,
            dash: look.dash,
            fill: look.fill,
            smoothing: DRAWING_SMOOTHING.iter().find(|x| x.0 == s.smoothing).unwrap_or(&DRAWING_SMOOTHING[1]).2,
            vary: s.vary,
            snap: s.snap,
            erase_parts: s.erase_parts,
        }
    }

    /// What the options show: the selection's look, or the tool's.
    fn look(&self, s: &DrawingSettings) -> Look {
        let one = self.board.selected().first().and_then(|i| self.board.drawing().items.get(*i));
        match one {
            Some(item) => Look {
                color: item.color,
                width: if let Shape::Text { size, .. } = item.shape { size } else { item.width },
                dash: item.dash,
                fill: item.fill,
            },
            None => match &self.typing {
                Some(t) => Look { color: t.color, width: t.size, ..tool_look(s, Tool::Text) },
                None => tool_look(s, self.tool),
            },
        }
    }

    /// Change what `now` has different from `was`. Returns whether a
    /// setting changed.
    fn set_look(&mut self, s: &mut DrawingSettings, was: Look, now: Look) -> bool {
        if was == now {
            return false;
        }
        if !self.board.selected().is_empty() {
            if now.color != was.color {
                self.board.restyle("color", |i| i.color = now.color);
            }
            if now.width != was.width {
                self.board.restyle("width", |i| match &mut i.shape {
                    Shape::Text { size, extent, .. } => {
                        let new = now.width.clamp(*TEXT_SIZE.start(), *TEXT_SIZE.end());
                        *extent *= new / *size;
                        *size = new;
                    }
                    _ => i.width = now.width.clamp(*WIDTH.start(), *WIDTH.end()),
                });
            }
            if now.dash != was.dash {
                self.board.restyle("dash", |i| i.dash = now.dash);
            }
            if now.fill != was.fill {
                self.board.restyle("fill", |i| {
                    if matches!(i.shape, Shape::Form(..)) {
                        i.fill = now.fill;
                    }
                });
            }
            return false;
        }
        if let Some(t) = self.typing.as_mut() {
            t.color = now.color;
            t.size = now.width.clamp(*TEXT_SIZE.start(), *TEXT_SIZE.end());
        }
        let tool = match self.tool {
            Tool::Select => return false,
            Tool::Eraser => {
                s.eraser_width = now.width.clamp(*ERASER.start(), *ERASER.end());
                return true;
            }
            Tool::Pen => &mut s.pen,
            Tool::Highlighter => &mut s.highlighter,
            Tool::Text => &mut s.text,
            Tool::Line | Tool::Arrow | Tool::Form(_) => &mut s.shapes,
        };
        let range = if self.tool == Tool::Text { TEXT_SIZE } else { WIDTH };
        *tool = DrawingTool {
            color: now.color.hex(),
            width: now.width.clamp(*range.start(), *range.end()),
            dash: now.dash.id().to_owned(),
            fill: now.fill.map(Rgba::hex).unwrap_or_default(),
        };
        true
    }
}

/// The options of a tool or of what is selected.
#[derive(Clone, Copy, PartialEq)]
struct Look {
    color: Rgba,
    /// Of lines and the eraser, or the size of text.
    width: f32,
    dash: Dash,
    fill: Option<Rgba>,
}

fn tool_width(t: &DrawingTool, default: f32, range: std::ops::RangeInclusive<f32>) -> f32 {
    if t.width.is_finite() && t.width > 0.0 { t.width.clamp(*range.start(), *range.end()) } else { default }
}

fn tool_look(s: &DrawingSettings, tool: Tool) -> Look {
    let (t, width, range) = match tool {
        Tool::Highlighter => (&s.highlighter, 18.0, WIDTH),
        Tool::Text => (&s.text, 20.0, TEXT_SIZE),
        Tool::Line | Tool::Arrow | Tool::Form(_) => (&s.shapes, 3.0, WIDTH),
        Tool::Eraser => {
            let width = if s.eraser_width.is_finite() { s.eraser_width.clamp(*ERASER.start(), *ERASER.end()) } else { 16.0 };
            return Look { color: Rgba::BLACK, width, dash: Dash::Solid, fill: None };
        }
        Tool::Select | Tool::Pen => (&s.pen, 3.0, WIDTH),
    };
    let fill = if matches!(tool, Tool::Form(_)) { Rgba::parse(&t.fill) } else { None };
    Look { color: Rgba::parse(&t.color).unwrap_or(Rgba::BLACK), width: tool_width(t, width, range), dash: Dash::from_id(&t.dash), fill }
}

// ----------------------------------------------------------------------
// The window
// ----------------------------------------------------------------------

/// What the header's buttons ask for.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Save,
    /// Close, asking first when something would be lost.
    Close,
    Discard,
}

/// Show the canvas window while a drawing is open.
pub fn show(ctx: &egui::Context, st: &mut AppState) {
    let Some(mut session) = st.notes_ui.drawing.take() else { return };
    // A press outside a menu closes the menu before it draws.
    let popup = egui::Popup::is_any_open(ctx);
    let viewport = ctx.content_rect().size();
    let size = (viewport - Vec2::splat(if viewport.x < 700.0 { 12.0 } else { 40.0 })).max(Vec2::splat(100.0));
    let frame = egui::Frame::window(&ctx.global_style()).inner_margin(12);
    let id = egui::Id::new("magnetite.drawing");
    let area = egui::Modal::default_area(id)
        .default_size(size)
        .anchor(egui::Align2::LEFT_TOP, (viewport - size) * 0.5)
        .constrain(false)
        .fade_in(false);
    let mut s = st.settings.drawing.clone();
    let ask = egui::Modal::new(id).area(area).frame(frame).show(ctx, |ui| {
        let inner = (size - frame.total_margin().sum()).max(Vec2::ZERO);
        let (_, bounds) = ui.allocate_space(inner);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(bounds).layout(Layout::top_down(Align::Min)));
        ui.shrink_clip_rect(bounds.expand(2.0));
        let pal = theme::palette(&ui, &st.settings);
        contents(&mut ui, &mut session, &mut s, &pal, popup)
    });
    if s != st.settings.drawing {
        st.settings.drawing = s;
        st.settings_dirty = true;
    }
    match ask.inner {
        Some(Ask::Save) => session.save(ctx, &st.settings.drawing),
        Some(Ask::Close) if session.changed() => session.asking = true,
        Some(Ask::Close | Ask::Discard) => {
            session.discard();
            ctx.request_repaint();
        }
        None => {}
    }
    st.notes_ui.drawing = Some(session);
}

fn contents(ui: &mut egui::Ui, session: &mut Session, s: &mut DrawingSettings, pal: &Palette, popup: bool) -> Option<Ask> {
    let ctx = ui.ctx().clone();
    let mut ask = header(ui, session, s, pal);
    let saving = session.saving();
    let Some(canvas) = session.canvas.as_mut() else {
        let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        egui::Spinner::new().paint_at(ui, Rect::from_center_size(rect.center(), Vec2::splat(28.0)));
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            ask = Some(Ask::Close);
        }
        return ask;
    };
    if ctx.input(|i| i.pointer.any_pressed()) {
        canvas.board.part_steps();
    }
    if std::mem::take(&mut canvas.board.full) {
        session.notice = Some("This drawing is full. Start another one for the rest.".into());
    }
    ui.add_enabled_ui(!saving, |ui| {
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(3.0, 4.0);
            tools(ui, canvas, s);
        });
        ui.add_space(6.0);
        if let Some(notice) = &session.notice {
            let mut close = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new(notice).color(pal.warn));
                close = icons::small_button(ui, Icon::Close, pal.muted, "Hide this").clicked();
            });
            ui.add_space(6.0);
            if close {
                session.notice = None;
            }
        }
        let room = ui.available_rect_before_wrap();
        if !saving && !popup {
            if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter)) {
                ask = Some(Ask::Save);
            }
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                if session.asking {
                    session.asking = false;
                } else if canvas.typing.is_some() {
                    canvas.finish_text();
                } else if canvas.board.dragging() {
                    canvas.board.cancel();
                } else if !canvas.board.selected().is_empty() {
                    canvas.board.select_none();
                } else {
                    ask = Some(Ask::Close);
                }
            }
            canvas.keys(&ctx, s, room);
        }
        // The canvas gets Tab and the arrows only while text is written.
        ctx.memory_mut(|m| m.set_focus_lock_filter(egui::Id::new("drawing_text"), EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: true }));
        canvas.show(ui, s, pal, popup);
    });
    ask
}

fn header(ui: &mut egui::Ui, session: &mut Session, s: &mut DrawingSettings, pal: &Palette) -> Option<Ask> {
    let mut ask = None;
    let (new, saving) = (matches!(session.target, Target::New { .. }), session.saving());
    ui.allocate_ui_with_layout(vec2(ui.available_width(), icons::BUTTON_H), Layout::right_to_left(Align::Center), |ui| {
        if session.asking {
            if ui.button(RichText::new("Discard").color(pal.danger)).clicked() {
                ask = Some(Ask::Discard);
            }
            if ui.button("Keep drawing").clicked() {
                session.asking = false;
            }
            ui.label(if new { "Discard this drawing?" } else { "Discard your changes?" });
            return;
        }
        let ready = session.canvas.as_ref().is_some_and(|c| !new || !c.board.drawing().items.is_empty() || c.typing.is_some());
        let key = ui.ctx().format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter));
        let label = if new { "Insert" } else { "Save" };
        let primary = egui::Button::new(RichText::new(label).color(on(pal.accent))).fill(pal.accent);
        if ui.add_enabled(ready && !saving, primary).on_hover_text(key).clicked() {
            ask = Some(Ask::Save);
        }
        if ui.add_enabled(!saving, egui::Button::new("Cancel")).on_hover_text("Esc").clicked() {
            ask = Some(Ask::Close);
        }
        if saving {
            ui.add(egui::Spinner::new().size(16.0));
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.heading(if new { "New drawing" } else { "Edit drawing" });
            let Some(canvas) = session.canvas.as_mut() else { return };
            ui.add_enabled_ui(!saving, |ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                icons::separator(ui);
                paper_menu(ui, canvas, s);
                icons::separator(ui);
                zoom_menu(ui, canvas);
            });
        });
    });
    ask
}

/// Text that shows on `fill`.
fn on(fill: Color32) -> Color32 {
    if Rgba([fill.r(), fill.g(), fill.b(), 255]).is_light() { Color32::BLACK } else { Color32::WHITE }
}

fn stay() -> egui::PopupCloseBehavior {
    MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).close_behavior
}

fn zoom_menu(ui: &mut egui::Ui, canvas: &mut Canvas) {
    let label = canvas.zoom.map_or_else(|| "Fit".to_owned(), |z| format!("{:.0}%", z * 100.0));
    let button = icons::menu_button(ui, label, "Zoom (Ctrl or Cmd and scroll, or pinch)");
    egui::Popup::menu(&button).show(|ui| {
        if ui.button("Fit all of it").clicked() {
            canvas.zoom = None;
        }
        for percent in [50.0, 100.0, 200.0, 400.0] {
            if ui.button(format!("{percent:.0}%")).clicked() {
                canvas.zoom = Some(percent / 100.0);
                canvas.pan = Vec2::ZERO;
            }
        }
    });
}

fn paper_menu(ui: &mut egui::Ui, canvas: &mut Canvas, s: &mut DrawingSettings) {
    let (size, paper) = (canvas.board.drawing().size, canvas.board.drawing().paper);
    let button = icons::menu_button(ui, "Paper", "Size, colour and pattern of the paper");
    egui::Popup::menu(&button).close_behavior(stay()).show(|ui| {
        ui.set_max_width(290.0);
        ui.label(RichText::new("Size").strong());
        ui.horizontal_wrapped(|ui| {
            for (_, name, side) in DRAWING_CANVASES {
                if ui.selectable_label(size == Vec2::from(side), name).clicked() {
                    canvas.board.set_size(side.into());
                }
            }
        });
        ui.horizontal(|ui| {
            let mut new = size;
            ui.add(crate::textbox::Number(egui::DragValue::new(&mut new.x).range(MIN_SIDE..=MAX_SIDE).speed(2.0).update_while_editing(false)));
            ui.label("×");
            ui.add(crate::textbox::Number(egui::DragValue::new(&mut new.y).range(MIN_SIDE..=MAX_SIDE).speed(2.0).update_while_editing(false)));
            if new != size {
                canvas.board.set_size(new);
            }
        });
        ui.add_space(4.0);
        ui.label(RichText::new("Colour").strong());
        let mut new = paper;
        ui.horizontal_wrapped(|ui| {
            for (color, name) in DRAWING_PAPERS {
                let Some(color) = Rgba::parse(color) else { continue };
                if ui.selectable_label(paper.color == color, name).clicked() {
                    new.color = color;
                }
            }
            let [r, g, b, a] = paper.color.0;
            let mut rgb = [r, g, b];
            if ui.color_edit_button_srgb(&mut rgb).on_hover_text("Any other colour").changed() {
                new.color = Rgba([rgb[0], rgb[1], rgb[2], a.max(1)]).opacity(255);
            }
        });
        ui.add_space(4.0);
        ui.label(RichText::new("Pattern").strong());
        ui.horizontal_wrapped(|ui| {
            for pattern in Pattern::ALL {
                if ui.selectable_label(paper.pattern == pattern, pattern.label()).clicked() {
                    new.pattern = pattern;
                }
            }
        });
        canvas.board.set_paper(new);
        ui.add_space(4.0);
        ui.separator();
        let named = DRAWING_CANVASES.iter().find(|c| Vec2::from(c.2) == size);
        let tip = if named.is_some() { "New drawings start with this size, colour and pattern" } else { "New drawings start with this colour and pattern" };
        if ui.button("Use for new drawings").on_hover_text(tip).clicked() {
            if let Some((id, ..)) = named {
                s.canvas = (*id).to_owned();
            }
            let Paper { color, pattern } = canvas.board.drawing().paper;
            (s.paper, s.pattern) = (color.hex(), pattern.id().to_owned());
            ui.close();
        }
    });
}

/// The tools, then the options of the one in use or of what is selected.
fn tools(ui: &mut egui::Ui, canvas: &mut Canvas, s: &mut DrawingSettings) {
    if ui.add_enabled_ui(canvas.board.can_undo(), |ui| icons::button(ui, Icon::Undo, false, "Undo")).inner.clicked() {
        canvas.finish_text();
        canvas.board.undo();
    }
    if ui.add_enabled_ui(canvas.board.can_redo(), |ui| icons::button(ui, Icon::Redo, false, "Redo")).inner.clicked() {
        canvas.finish_text();
        canvas.board.redo();
    }
    icons::separator(ui);
    for (tool, icon, tip) in TOOLS {
        if icons::button(ui, icon, canvas.tool == tool, tip).clicked() {
            canvas.pick(tool);
        }
    }
    icons::separator(ui);
    let items: Vec<&Item> = canvas.board.selected().iter().filter_map(|i| canvas.board.drawing().items.get(*i)).map(|i| &**i).collect();
    let some = !items.is_empty();
    let any = |f: fn(&Shape) -> bool| items.iter().any(|i| f(&i.shape));
    let text = if some { matches!(items[0].shape, Shape::Text { .. }) } else { canvas.tool == Tool::Text };
    let forms = if some { any(|x| matches!(x, Shape::Form(..))) } else { matches!(canvas.tool, Tool::Form(_)) };
    let lines = if some { any(|x| !matches!(x, Shape::Text { .. })) } else { !matches!(canvas.tool, Tool::Text | Tool::Eraser | Tool::Select) };
    let eraser = !some && canvas.tool == Tool::Eraser;
    if some || canvas.tool != Tool::Select {
        let was = canvas.look(s);
        let mut now = was;
        if !eraser {
            colors(ui, &mut now, s);
            ui.add_space(4.0);
        }
        width(ui, &mut now, text, eraser);
        if lines {
            keep_whole(ui, 90.0);
            egui::ComboBox::from_id_salt("drawing_dash").width(74.0).selected_text(now.dash.label()).show_ui(ui, |ui| {
                for dash in Dash::ALL {
                    ui.selectable_value(&mut now.dash, dash, dash.label());
                }
            });
        }
        if forms {
            fill(ui, &mut now);
        }
        if eraser {
            for (parts, label, tip) in [(false, "Whole strokes", "Take away what the eraser touches"), (true, "Parts", "Cut strokes where the eraser goes")] {
                if icons::text_button(ui, label, s.erase_parts == parts, tip).clicked() {
                    s.erase_parts = parts;
                }
            }
        }
        canvas.set_look(s, was, now);
    }
    if some {
        icons::separator(ui);
        if icons::button(ui, Icon::ArrowUp, false, "Bring to the front").clicked() {
            canvas.board.arrange(true);
        }
        if icons::button(ui, Icon::ArrowDown, false, "Send to the back").clicked() {
            canvas.board.arrange(false);
        }
        if icons::button(ui, Icon::Copy, false, "Duplicate").clicked() {
            canvas.board.paste(&canvas.board.copied());
        }
        if icons::button(ui, Icon::Trash, false, "Delete").clicked() {
            canvas.board.delete();
        }
    }
    more(ui, canvas, s);
}

fn colors(ui: &mut egui::Ui, now: &mut Look, s: &mut DrawingSettings) {
    let mut reset = false;
    for i in 0..s.colors.len().min(24) {
        let Some(color) = Rgba::parse(&s.colors[i]).map(|c| c.opacity(255)) else { continue };
        let chosen = now.color.opacity(255) == color;
        let (rect, response) = ui.allocate_exact_size(vec2(20.0, icons::BUTTON_H), Sense::click());
        response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), chosen, color.hex()));
        let around = if chosen { Stroke::new(2.0, theme::current(ui).accent) } else { Stroke::new(1.0, theme::current(ui).border) };
        ui.painter().circle(rect.center(), 7.0, color.color(), Stroke::new(1.0, theme::current(ui).border));
        if chosen || response.hovered() {
            ui.painter().circle_stroke(rect.center(), 9.0, around);
        }
        if response.clicked() {
            // Its opacity stays: a highlighter goes on being see-through.
            now.color = color.opacity(now.color.0[3]);
        }
        egui::Popup::context_menu(&response).close_behavior(stay()).show(|ui| {
            ui.label("Change this colour");
            ui.spacing_mut().slider_width = 220.0;
            let mut new = color.color();
            if egui::color_picker::color_picker_color32(ui, &mut new, egui::color_picker::Alpha::Opaque) {
                s.colors[i] = Rgba([new.r(), new.g(), new.b(), 255]).hex();
            }
            if ui.button("Reset all colours").clicked() {
                reset = true;
                ui.close();
            }
        });
        response.on_hover_text("Right-click to change this colour");
    }
    if reset {
        s.colors = DRAWING_COLORS.map(str::to_owned).to_vec();
    }
    ui.spacing_mut().interact_size.x = 28.0;
    let mut rgba = now.color.0;
    if ui.color_edit_button_srgba_unmultiplied(&mut rgba).on_hover_text("Any colour, and how see-through it is").changed() {
        now.color = Rgba(rgba);
    }
}

/// Starts a new row for a control `wide` points wide that wouldn't fit in this
/// one. egui wraps single buttons itself, but not a control made of several.
fn keep_whole(ui: &mut egui::Ui, wide: f32) {
    if ui.available_size_before_wrap().x < wide {
        ui.end_row();
    }
}

fn width(ui: &mut egui::Ui, now: &mut Look, text: bool, eraser: bool) {
    let (range, tip) = match (text, eraser) {
        (true, _) => (TEXT_SIZE, "Size of the text ([ and ])"),
        (_, true) => (ERASER, "Size of the eraser ([ and ])"),
        _ => (WIDTH, "Thickness ([ and ])"),
    };
    ui.spacing_mut().slider_width = 90.0;
    keep_whole(ui, 150.0);
    let slider = egui::Slider::new(&mut now.width, range).logarithmic(true).step_by(0.5).max_decimals(1).handle_shape(egui::style::HandleShape::Circle);
    ui.add(slider).on_hover_text(tip);
}

fn fill(ui: &mut egui::Ui, now: &mut Look) {
    if icons::text_button(ui, "Fill", now.fill.is_some(), "Colour the inside of shapes").clicked() {
        now.fill = if now.fill.is_some() { None } else { Some(now.color.opacity(70)) };
    }
    if let Some(Rgba(rgba)) = &mut now.fill {
        ui.color_edit_button_srgba_unmultiplied(rgba).on_hover_text("Colour of the inside");
    }
}

fn more(ui: &mut egui::Ui, canvas: &mut Canvas, s: &mut DrawingSettings) {
    let button = icons::button(ui, Icon::More, false, "More options");
    egui::Popup::menu(&button).close_behavior(stay()).show(|ui| {
        ui.checkbox(&mut s.snap, "Snap lines and shapes to the grid");
        ui.checkbox(&mut s.vary, "Pen pressure or speed changes thickness");
        ui.horizontal(|ui| {
            ui.label("Smooth strokes");
            for (id, name, _) in DRAWING_SMOOTHING {
                if ui.selectable_label(s.smoothing == id, name).clicked() {
                    s.smoothing = id.to_owned();
                }
            }
        });
        ui.separator();
        let some = !canvas.board.drawing().items.is_empty();
        if ui.add_enabled(some, egui::Button::new("Select all")).clicked() {
            canvas.pick(Tool::Select);
            canvas.board.select_all();
            ui.close();
        }
        if ui.add_enabled(some, egui::Button::new("Clear everything")).on_hover_text("Undo brings it back").clicked() {
            canvas.finish_text();
            canvas.board.clear();
            ui.close();
        }
    });
}
