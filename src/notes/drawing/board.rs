//! Editing a drawing: what the pointer and the commands do to it, with
//! undo. It knows nothing of the window, and keeps which part of the
//! canvas has to be drawn again (`dirty`).

use std::sync::Arc;

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};

use super::raster::smooth;
use super::{Dash, Dot, Drawing, Form, Item, Paper, Pattern, Rgba, Shape, TEXT_SIZE, WIDTH};

/// Most steps Undo goes back.
const MAX_UNDO: usize = 300;
/// Lines and shapes snap to half squares of the paper.
const SNAP: f32 = Pattern::STEP / 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Select,
    Pen,
    Highlighter,
    Eraser,
    Line,
    Arrow,
    Form(Form),
    Text,
}

/// How the tools draw, from the options above the canvas.
#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub color: Rgba,
    pub width: f32,
    pub dash: Dash,
    pub fill: Option<Rgba>,
    /// How much a pen's shakes are evened out, 0 to 1.
    pub smoothing: f32,
    /// The pen's width follows its pressure, or else its speed.
    pub vary: bool,
    pub snap: bool,
    /// The eraser cuts strokes where it goes instead of taking them whole.
    pub erase_parts: bool,
}

/// The pointer on the canvas.
#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub at: Pos2,
    /// Of a pen that tells, 0 to 1.
    pub press: Option<f32>,
    /// In seconds.
    pub time: f64,
    /// Shift: straight, or as wide as high.
    pub even: bool,
    /// Alt: from the middle.
    pub center: bool,
    /// A pixel or so on the screen, in points of the canvas.
    pub pixel: f32,
}

/// A handle of the selection: -1, 0 or 1 across and down, or a line's end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Handle {
    Side(Vec2),
    From,
    To,
}

#[derive(Debug)]
enum Drag {
    Draw { start: Pos2, item: Item, last: Pointer, speed: f32 },
    Erase { last: Pos2, step: bool },
    /// The items as they were, moved or stretched from `at`.
    Move { at: Pos2, was: Vec<(usize, Arc<Item>)>, step: bool },
    Stretch { handle: Handle, frame: Rect, was: Vec<(usize, Arc<Item>)>, step: bool },
    Area { from: Pos2, to: Pos2, had: Vec<usize> },
}

#[derive(Clone)]
struct Step {
    size: Vec2,
    paper: Paper,
    items: Vec<Arc<Item>>,
}

pub struct Board {
    drawing: Drawing,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Changes with one name in a row (a slider moving) are one step.
    joined: Option<&'static str>,
    selected: Vec<usize>,
    drag: Option<Drag>,
    /// What to draw again, in points.
    dirty: Rect,
    /// Goes up with each change.
    changes: u64,
    /// Something didn't fit any more.
    pub full: bool,
}

impl Board {
    pub fn new(drawing: Drawing) -> Self {
        Self { drawing, undo: Vec::new(), redo: Vec::new(), joined: None, selected: Vec::new(), drag: None, dirty: Rect::NOTHING, changes: 0, full: false }
    }

    pub fn drawing(&self) -> &Drawing {
        &self.drawing
    }

    pub fn changes(&self) -> u64 {
        self.changes
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Whether the pointer is in the middle of something.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn selected(&self) -> &[usize] {
        &self.selected
    }

    /// The rectangle being dragged over items to select them.
    pub fn marquee(&self) -> Option<Rect> {
        match &self.drag {
            Some(Drag::Area { from, to, .. }) => Some(Rect::from_two_pos(*from, *to)),
            _ => None,
        }
    }

    /// The items and the one being drawn, from the back to the front.
    pub fn shown(&self) -> impl Iterator<Item = &Item> {
        let live = match &self.drag {
            Some(Drag::Draw { item, .. }) => Some(item),
            _ => None,
        };
        self.drawing.items.iter().map(|i| &**i).chain(live)
    }

    pub fn take_dirty(&mut self) -> Option<Rect> {
        let dirty = std::mem::replace(&mut self.dirty, Rect::NOTHING);
        (dirty != Rect::NOTHING).then_some(dirty)
    }

    fn touch(&mut self, r: Rect) {
        self.dirty = self.dirty.union(r);
    }

    /// Keep the drawing as it is for Undo, before it changes.
    fn step(&mut self, joined: Option<&'static str>) {
        self.changes += 1;
        if joined.is_some() && self.joined == joined {
            return;
        }
        self.joined = joined;
        self.redo.clear();
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.now());
    }

    /// The next change is a step of its own, even like the one before.
    pub fn part_steps(&mut self) {
        self.joined = None;
    }

    fn now(&self) -> Step {
        Step { size: self.drawing.size, paper: self.drawing.paper, items: self.drawing.items.clone() }
    }

    pub fn undo(&mut self) {
        self.cancel();
        if let Some(step) = self.undo.pop() {
            let now = self.go_to(step);
            self.redo.push(now);
        }
    }

    pub fn redo(&mut self) {
        self.cancel();
        if let Some(step) = self.redo.pop() {
            let now = self.go_to(step);
            self.undo.push(now);
        }
    }

    fn go_to(&mut self, step: Step) -> Step {
        let now = self.now();
        // Only what differs is drawn again.
        let same = |(a, b): &(&Arc<Item>, &Arc<Item>)| Arc::ptr_eq(a, b);
        let front = now.items.iter().zip(&step.items).take_while(same).count();
        let (a, b) = (&now.items[front..], &step.items[front..]);
        let back = a.iter().rev().zip(b.iter().rev()).take_while(same).count();
        for item in a[..a.len() - back].iter().chain(&b[..b.len() - back]) {
            self.dirty = self.dirty.union(item.bounds());
        }
        (self.drawing.size, self.drawing.paper, self.drawing.items) = (step.size, step.paper, step.items);
        self.selected.clear();
        self.joined = None;
        self.changes += 1;
        now
    }

    /// Whether more of this fits; if not, the window says so.
    fn fits(&mut self, items: &[Arc<Item>]) -> bool {
        let fits = self.drawing.takes(None, items.iter().map(|i| &**i));
        self.full |= !fits;
        fits
    }

    fn add(&mut self, items: Vec<Arc<Item>>) -> bool {
        if items.is_empty() || !self.fits(&items) {
            return false;
        }
        self.step(None);
        for item in items {
            self.touch(item.bounds());
            self.drawing.items.push(item);
        }
        true
    }

    fn replace(&mut self, index: usize, item: Item) {
        if let Some(old) = self.drawing.items.get_mut(index) {
            self.dirty = self.dirty.union(old.bounds()).union(item.bounds());
            *old = Arc::new(item);
        }
    }

    // ------------------------------------------------------------------
    // The pointer
    // ------------------------------------------------------------------

    /// The front item under `p`: one drawn there, else a shape around it.
    pub fn item_at(&self, p: Pos2, reach: f32) -> Option<usize> {
        let items = &self.drawing.items;
        items.iter().rposition(|i| i.is_at(p, reach)).or_else(|| items.iter().rposition(|i| matches!(i.shape, Shape::Form(_, r) if r.contains(p))))
    }

    /// The rectangle around the selected items.
    pub fn frame(&self) -> Option<Rect> {
        let r = self.selected.iter().filter_map(|i| self.drawing.items.get(*i)).fold(Rect::NOTHING, |r, i| r.union(i.frame()));
        (r != Rect::NOTHING).then_some(r)
    }

    /// The selection's handles and where they are.
    pub fn handles(&self) -> Vec<(Handle, Pos2)> {
        if let [one] = self.selected[..] {
            if let Some(Shape::Line { from, to, .. }) = self.drawing.items.get(one).map(|i| &i.shape) {
                return vec![(Handle::From, *from), (Handle::To, *to)];
            }
        }
        let Some(r) = self.frame() else { return Vec::new() };
        let sides = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];
        // One that can't be stretched that way (a flat or a tiny one) has no handle there.
        sides
            .into_iter()
            .filter(|(x, y)| (*x == 0 || r.width() > 1.0) && (*y == 0 || r.height() > 1.0))
            .map(|(x, y)| {
                let side = vec2(x as f32, y as f32);
                (Handle::Side(side), r.center() + r.size() / 2.0 * side)
            })
            .collect()
    }

    pub fn handle_at(&self, p: Pos2, reach: f32) -> Option<Handle> {
        self.handles().into_iter().filter(|(_, at)| at.distance(p) <= reach).min_by(|a, b| a.1.distance(p).total_cmp(&b.1.distance(p))).map(|(h, _)| h)
    }

    /// The button went down. `add`: Shift adds to the selection.
    pub fn press(&mut self, tool: Tool, style: &Style, p: Pointer) {
        self.cancel();
        self.joined = None;
        let start = if style.snap { snapped(p.at) } else { p.at };
        let shape = match tool {
            Tool::Select => return self.press_select(p),
            Tool::Eraser => {
                self.selected.clear();
                self.drag = Some(Drag::Erase { last: p.at, step: false });
                return self.erase(p.at, p.at, style);
            }
            Tool::Text => return,
            Tool::Pen | Tool::Highlighter => Shape::Ink(vec![Dot { at: p.at, press: first_press(style, tool, p) }]),
            Tool::Line => Shape::Line { from: start, to: start, heads: [false, false] },
            Tool::Arrow => Shape::Line { from: start, to: start, heads: [false, true] },
            Tool::Form(form) => Shape::Form(form, Rect::from_min_max(start, start)),
        };
        self.selected.clear();
        let width = style.width.clamp(*WIDTH.start(), *WIDTH.end());
        let ink = matches!(shape, Shape::Ink(_));
        let item = Item { shape, color: style.color, width, dash: style.dash, fill: style.fill.filter(|_| !ink) };
        self.touch(item.bounds());
        self.drag = Some(Drag::Draw { start, item, last: p, speed: 0.0 });
    }

    fn press_select(&mut self, p: Pointer) {
        let reach = 6.0 * p.pixel;
        if let Some(handle) = self.handle_at(p.at, reach * 1.5) {
            if let Some(frame) = self.frame() {
                self.drag = Some(Drag::Stretch { handle, frame, was: self.taken(), step: false });
                return;
            }
        }
        match self.item_at(p.at, reach) {
            Some(i) => {
                match self.selected.binary_search(&i) {
                    Ok(at) if p.even => {
                        self.selected.remove(at);
                        return;
                    }
                    Ok(_) => {}
                    Err(at) if p.even => self.selected.insert(at, i),
                    Err(_) => self.selected = vec![i],
                }
                self.drag = Some(Drag::Move { at: p.at, was: self.taken(), step: false });
            }
            // Anywhere inside the frame of several moves them together.
            None if !p.even && self.selected.len() > 1 && self.frame().is_some_and(|f| f.contains(p.at)) => {
                self.drag = Some(Drag::Move { at: p.at, was: self.taken(), step: false });
            }
            None => {
                if !p.even {
                    self.selected.clear();
                }
                self.drag = Some(Drag::Area { from: p.at, to: p.at, had: self.selected.clone() });
            }
        }
    }

    fn taken(&self) -> Vec<(usize, Arc<Item>)> {
        self.selected.iter().filter_map(|i| Some((*i, Arc::clone(self.drawing.items.get(*i)?)))).collect()
    }

    /// The pointer moved with the button down.
    pub fn drag(&mut self, style: &Style, p: Pointer) {
        let Some(mut drag) = self.drag.take() else { return };
        match &mut drag {
            Drag::Draw { start, item, last, speed } => {
                let before = item.bounds();
                let dirty = extend(item, *start, last, speed, style, p);
                self.touch(dirty.unwrap_or_else(|| before.union(item.bounds())));
            }
            Drag::Erase { last, .. } => {
                let from = std::mem::replace(last, p.at);
                self.drag = Some(drag);
                self.erase(from, p.at, style);
                return;
            }
            Drag::Move { at, was, step } => {
                let mut by = p.at - *at;
                if p.even {
                    by = if by.x.abs() > by.y.abs() { vec2(by.x, 0.0) } else { vec2(0.0, by.y) };
                }
                if style.snap {
                    let corner = was.iter().fold(Rect::NOTHING, |r, (_, i)| r.union(i.frame())).min;
                    by = snapped(corner + by) - corner;
                }
                if !*step && (p.at - *at).length() < 3.0 * p.pixel {
                    self.drag = Some(drag); // still a click
                    return;
                }
                self.change_from(was, step, |item| item.moved(by));
            }
            Drag::Stretch { handle, frame, was, step } => {
                let to = if style.snap { snapped(p.at) } else { p.at };
                let (handle, frame) = (*handle, *frame);
                self.change_from(was, step, |item| stretch(item, handle, frame, to, p));
            }
            Drag::Area { from, to, had } => {
                *to = p.at;
                let r = Rect::from_two_pos(*from, *to);
                let inside = |i: &Item| r.contains_rect(i.frame());
                self.selected = self.drawing.items.iter().enumerate().filter(|(i, item)| had.contains(i) || inside(item)).map(|(i, _)| i).collect();
            }
        }
        self.drag = Some(drag);
    }

    fn change_from(&mut self, was: &[(usize, Arc<Item>)], step: &mut bool, change: impl Fn(&Item) -> Item) {
        if !std::mem::replace(step, true) {
            self.step(None);
        }
        self.changes += 1;
        for (i, item) in was {
            self.replace(*i, change(item));
        }
    }

    /// The button went up.
    pub fn release(&mut self, p: Pointer) {
        if let Some(Drag::Draw { item: Item { shape: Shape::Ink(dots), .. }, .. }) = &mut self.drag {
            // The stroke goes all the way to where the pen was lifted.
            if let Some(last) = dots.last().copied().filter(|d| !p.even && d.at.distance(p.at) > p.pixel) {
                dots.push(Dot { at: p.at, ..last });
            }
        }
        let Some(Drag::Draw { item, start, .. }) = self.drag.take() else { return };
        self.touch(item.bounds());
        let kept = match &item.shape {
            Shape::Ink(dots) => !dots.is_empty(),
            // A click without moving draws no line or shape.
            _ => p.at.distance(start) > 2.0 * p.pixel && item.frame().size().max_elem() > 0.5,
        };
        if kept {
            self.add(vec![Arc::new(item)]);
        }
    }

    /// Leave what the pointer is doing; a stroke not finished goes.
    pub fn cancel(&mut self) {
        match self.drag.take() {
            Some(Drag::Draw { item, .. }) => self.touch(item.bounds()),
            Some(Drag::Move { was, step: true, .. } | Drag::Stretch { was, step: true, .. }) => {
                self.changes += 1;
                for (i, item) in was {
                    self.replace(i, (*item).clone());
                }
            }
            _ => {}
        }
    }

    fn erase(&mut self, from: Pos2, to: Pos2, style: &Style) {
        let radius = style.width / 2.0;
        let n = (from.distance(to) / radius.max(1.0)).ceil().clamp(1.0, 2000.0) as usize;
        let way: Vec<Pos2> = (0..=n).map(|i| from.lerp(to, i as f32 / n as f32)).collect();
        let hits = |item: &Item| {
            if !item.bounds().expand(radius).intersects(Rect::from_two_pos(from, to)) {
                return false;
            }
            // Cutting a line on a coloured shape leaves the shape: only its
            // outline takes it away.
            let outline = (style.erase_parts && item.fill.is_some()).then(|| Item { fill: None, ..item.clone() });
            let item = outline.as_ref().unwrap_or(item);
            item.is_on_way(&way, radius)
        };
        let hit: Vec<usize> = self.drawing.items.iter().enumerate().filter(|(_, i)| hits(i)).map(|(i, _)| i).collect();
        if hit.is_empty() {
            return;
        }
        let first = match &mut self.drag {
            Some(Drag::Erase { step, .. }) => !std::mem::replace(step, true),
            _ => true,
        };
        if first {
            self.step(None);
        }
        self.changes += 1;
        for i in hit.into_iter().rev() {
            let item = Arc::clone(&self.drawing.items[i]);
            self.touch(item.bounds());
            let parts = if style.erase_parts { cut(&item, from, to, radius) } else { Vec::new() };
            if parts.is_empty() || self.drawing.takes(Some(i), &parts) {
                self.drawing.items.splice(i..=i, parts.into_iter().map(Arc::new));
            } else {
                self.full = true;
            }
        }
    }

    // ------------------------------------------------------------------
    // Commands
    // ------------------------------------------------------------------

    pub fn select_all(&mut self) {
        self.selected = (0..self.drawing.items.len()).collect();
    }

    pub fn select_none(&mut self) {
        self.selected.clear();
    }

    pub fn delete(&mut self) {
        if self.selected.is_empty() {
            return;
        }
        self.cancel();
        self.step(None);
        for i in std::mem::take(&mut self.selected).into_iter().rev() {
            if i < self.drawing.items.len() {
                let item = self.drawing.items.remove(i);
                self.touch(item.bounds());
            }
        }
    }

    pub fn copied(&self) -> Vec<Arc<Item>> {
        self.taken().into_iter().map(|(_, i)| i).collect()
    }

    /// Add copies of `items`, a little beside them, and select those.
    pub fn paste(&mut self, items: &[Arc<Item>]) {
        self.cancel();
        let copies: Vec<_> = items.iter().map(|i| Arc::new(i.moved(vec2(SNAP, SNAP)))).collect();
        let from = self.drawing.items.len();
        if self.add(copies) {
            self.selected = (from..self.drawing.items.len()).collect();
        }
    }

    pub fn nudge(&mut self, by: Vec2) {
        self.restyle("nudge", |item| *item = item.moved(by));
    }

    /// Change the selected items. Calls in a row with one `name` are one
    /// step of Undo.
    pub fn restyle(&mut self, name: &'static str, change: impl Fn(&mut Item)) {
        let changed: Vec<(usize, Item)> = self
            .taken()
            .into_iter()
            .filter_map(|(i, was)| {
                let mut item = (*was).clone();
                change(&mut item);
                (item != *was).then_some((i, item))
            })
            .collect();
        if changed.is_empty() {
            return;
        }
        self.step(Some(name));
        for (i, item) in changed {
            self.replace(i, item);
        }
    }

    /// Bring the selected items in front of the others, or behind them.
    pub fn arrange(&mut self, front: bool) {
        let was = self.taken();
        let n = self.drawing.items.len();
        let there = if front { n - was.len()..n } else { 0..was.len() };
        if was.is_empty() || there.clone().eq(self.selected.iter().copied()) {
            return;
        }
        self.cancel();
        self.step(None);
        for i in self.selected.iter().rev() {
            self.drawing.items.remove(*i);
        }
        let at = if front { self.drawing.items.len() } else { 0 };
        for (_, item) in &was {
            self.dirty = self.dirty.union(item.bounds());
        }
        self.drawing.items.splice(at..at, was.into_iter().map(|(_, i)| i));
        self.selected = there.collect();
    }

    pub fn clear(&mut self) {
        self.select_all();
        self.delete();
    }

    pub fn set_paper(&mut self, paper: Paper) {
        if paper != self.drawing.paper {
            self.step(Some("paper"));
            self.drawing.paper = paper;
        }
    }

    pub fn set_size(&mut self, size: Vec2) {
        let size = super::clean_size(size);
        if size != self.drawing.size {
            self.step(Some("size"));
            self.drawing.size = size;
        }
    }

    /// Write `text` in place of the text item `index`, or as a new one.
    /// Empty text takes the item away.
    pub fn write(&mut self, index: Option<usize>, item: Item) {
        let Shape::Text { text, .. } = &item.shape else { return };
        let empty = text.trim().is_empty();
        match index {
            Some(i) if empty => {
                self.selected = vec![i];
                self.delete();
            }
            Some(i) => {
                if self.drawing.items.get(i).is_some_and(|was| **was != item) {
                    if self.drawing.takes(Some(i), [&item]) {
                        self.step(None);
                        self.replace(i, item);
                    } else {
                        self.full = true;
                    }
                }
            }
            None if !empty => {
                self.add(vec![Arc::new(item)]);
            }
            None => {}
        }
    }
}

fn first_press(style: &Style, tool: Tool, p: Pointer) -> f32 {
    match p.press.filter(|_| style.vary && tool == Tool::Pen) {
        Some(force) => pressed(force),
        None => 1.0,
    }
}

/// How wide a pen pressed this hard draws.
fn pressed(force: f32) -> f32 {
    if force.is_finite() { (0.25 + force * 0.9).clamp(0.25, 1.0) } else { 1.0 }
}

fn snapped(p: Pos2) -> Pos2 {
    pos2((p.x / SNAP).round() * SNAP, (p.y / SNAP).round() * SNAP)
}

/// `to`, turned about `from` to the nearest 15 degrees.
fn straight(from: Pos2, to: Pos2) -> Pos2 {
    let d = to - from;
    let turn = std::f32::consts::PI / 12.0;
    from + Vec2::angled((d.angle() / turn).round() * turn) * d.length()
}

/// Draw `item` on to the pointer. Returns the part changed when that is
/// less than all of it.
fn extend(item: &mut Item, start: Pos2, last: &mut Pointer, speed: &mut f32, style: &Style, p: Pointer) -> Option<Rect> {
    let to = if style.snap { snapped(p.at) } else { p.at };
    let highlighter = item.color.0[3] < 255;
    match &mut item.shape {
        Shape::Ink(dots) if p.even => {
            // A straight stroke from where it began.
            dots.truncate(1);
            dots.push(Dot { at: straight(start, p.at), press: 1.0 });
            *last = p;
            None
        }
        Shape::Ink(dots) => {
            let end = dots.last().copied()?;
            let at = end.at.lerp(p.at, 1.0 - style.smoothing.clamp(0.0, 0.9));
            if end.at.distance(at) < p.pixel.clamp(0.1, 1.5) {
                return Some(Rect::NOTHING);
            }
            let press = match p.press {
                _ if !style.vary || highlighter => 1.0,
                Some(force) => pressed(force),
                None => {
                    let took = (p.time - last.time).max(0.001) as f32;
                    // Per second on the screen, not on the paper.
                    let now = last.at.distance(p.at) / p.pixel.max(0.01) / took;
                    *speed += (now - *speed) * 0.25;
                    (1.1 - *speed / 2500.0).clamp(0.35, 1.0)
                }
            };
            dots.push(Dot { at, press: end.press + (press - end.press) * 0.5 });
            *last = p;
            // The curve bends up to two points back.
            let tail = &dots[dots.len().saturating_sub(4)..];
            Some(tail.iter().fold(Rect::NOTHING, |r, d| r.union(Rect::from_min_max(d.at, d.at))).expand(item.width / 2.0))
        }
        Shape::Line { to: end, .. } => {
            *end = if p.even { straight(start, p.at) } else { to };
            None
        }
        Shape::Form(_, r) => {
            let mut d = to - start;
            if p.even {
                let side = d.abs().max_elem();
                d = vec2(side.copysign(d.x), side.copysign(d.y));
            }
            *r = if p.center { Rect::from_center_size(start, d.abs() * 2.0) } else { Rect::from_two_pos(start, start + d) };
            None
        }
        Shape::Text { .. } => None,
    }
}

/// `item` with the handle of its frame at `to`.
fn stretch(item: &Item, handle: Handle, frame: Rect, to: Pos2, p: Pointer) -> Item {
    let side = match (handle, &item.shape) {
        (Handle::Side(side), _) => side,
        (_, Shape::Line { from, to: end, heads }) => {
            let still = if handle == Handle::From { end } else { from };
            let at = if p.even { straight(*still, p.at) } else { to };
            let (from, to) = if handle == Handle::From { (at, *end) } else { (*from, at) };
            return Item { shape: Shape::Line { from: super::clamp(from), to: super::clamp(to), heads: *heads }, ..item.clone() };
        }
        _ => return item.clone(),
    };
    let mut new = frame;
    let axis = |side: f32, min: &mut f32, max: &mut f32, to: f32| match side {
        s if s < 0.0 => *min = to,
        s if s > 0.0 => *max = to,
        _ => {}
    };
    axis(side.x, &mut new.min.x, &mut new.max.x, to.x);
    axis(side.y, &mut new.min.y, &mut new.max.y, to.y);
    // Text keeps its shape; so does everything with Shift.
    let text = matches!(item.shape, Shape::Text { .. });
    if (p.even || text) && side.x != 0.0 && side.y != 0.0 {
        let grown = (new.width() / frame.width().max(0.1)).abs().max((new.height() / frame.height().max(0.1)).abs());
        let size = frame.size() * grown;
        let (w, h) = (size.x.copysign(new.width()), size.y.copysign(new.height()));
        if side.x < 0.0 { new.min.x = new.max.x - w } else { new.max.x = new.min.x + w }
        if side.y < 0.0 { new.min.y = new.max.y - h } else { new.max.y = new.min.y + h }
    }
    item.stretched(frame, new)
}

/// What is left of `item` after an eraser goes over it from `from` to `to`.
/// Strokes, lines and unfilled shapes are cut; the rest goes whole.
fn cut(item: &Item, from: Pos2, to: Pos2, radius: f32) -> Vec<Item> {
    let dots = match &item.shape {
        Shape::Ink(dots) => smooth(dots),
        Shape::Line { from, to, heads: [false, false] } => [*from, *to].map(|at| Dot { at, press: 1.0 }).to_vec(),
        Shape::Form(form, r) if item.fill.is_none() => {
            let mut outline = form.outline(*r);
            outline.extend(outline.first().copied());
            outline.into_iter().map(|at| Dot { at, press: 1.0 }).collect()
        }
        _ => return Vec::new(),
    };
    // Close enough together that the cut lands where the eraser was.
    let gap = (radius / 2.0).clamp(1.0, 4.0);
    let mut fine: Vec<Dot> = dots.first().copied().into_iter().collect();
    for w in dots.windows(2) {
        let n = (w[0].at.distance(w[1].at) / gap).ceil().clamp(1.0, 20_000.0) as usize;
        fine.extend((1..=n).map(|i| {
            let t = i as f32 / n as f32;
            Dot { at: w[0].at.lerp(w[1].at, t), press: w[0].press + (w[1].press - w[0].press) * t }
        }));
    }
    let reach = radius + item.width / 2.0;
    fine.split(|d| super::near(d.at, from, to) <= reach)
        .filter(|run| run.len() > 1)
        .map(|run| Item { shape: Shape::Ink(run.to_vec()), fill: None, ..item.clone() })
        .collect()
}

/// A text item at `at`; `extent` is measured by the caller.
pub fn text_item(at: Pos2, size: f32, text: String, color: Rgba, extent: Vec2) -> Item {
    let size = size.clamp(*TEXT_SIZE.start(), *TEXT_SIZE.end());
    Item { shape: Shape::Text { at, size, text, extent }, color, width: *WIDTH.start(), dash: Dash::Solid, fill: None }
}

#[cfg(test)]
mod tests {
    use super::super::file::tests::sample;
    use super::*;

    const STYLE: Style =
        Style { color: Rgba::BLACK, width: 4.0, dash: Dash::Solid, fill: None, smoothing: 0.0, vary: false, snap: false, erase_parts: false };

    fn at(x: f32, y: f32) -> Pointer {
        Pointer { at: pos2(x, y), press: None, time: 0.0, even: false, center: false, pixel: 1.0 }
    }

    fn board() -> Board {
        Board::new(Drawing::new(vec2(400.0, 300.0), Paper { color: Rgba::WHITE, pattern: Pattern::Blank }))
    }

    fn pull(b: &mut Board, tool: Tool, style: &Style, path: &[(f32, f32)], even: bool) {
        let mut points = path.iter().map(|&(x, y)| Pointer { even, ..at(x, y) });
        b.press(tool, style, points.next().unwrap());
        let mut last = at(path[0].0, path[0].1);
        for p in points {
            b.drag(style, p);
            last = p;
        }
        b.release(last);
    }

    #[test]
    fn strokes_and_shapes_are_drawn_and_undone() {
        let mut b = board();
        pull(&mut b, Tool::Pen, &STYLE, &[(10.0, 10.0), (50.0, 10.0), (50.0, 60.0)], false);
        pull(&mut b, Tool::Form(Form::Rect), &STYLE, &[(100.0, 100.0), (160.0, 120.0)], true);
        pull(&mut b, Tool::Arrow, &STYLE, &[(10.0, 200.0), (110.0, 203.0)], true);
        // A click draws a dot with the pen and nothing with a shape.
        pull(&mut b, Tool::Pen, &STYLE, &[(5.0, 5.0)], false);
        pull(&mut b, Tool::Form(Form::Rect), &STYLE, &[(5.0, 5.0)], false);
        let items = &b.drawing().items;
        assert_eq!(items.len(), 4);
        assert!(matches!(&items[0].shape, Shape::Ink(d) if d.len() == 3));
        assert_eq!(items[1].frame(), Rect::from_min_max(pos2(100.0, 100.0), pos2(160.0, 160.0)));
        assert!(matches!(items[2].shape, Shape::Line { to, heads: [false, true], .. } if to.y == 200.0));
        let all = b.drawing().clone();
        (0..4).for_each(|_| b.undo());
        assert!(b.drawing().items.is_empty() && !b.can_undo());
        (0..4).for_each(|_| b.redo());
        assert_eq!(*b.drawing(), all);
    }

    #[test]
    fn undo_draws_again_only_what_changed() {
        let mut b = Board::new(sample());
        b.press(Tool::Select, &STYLE, at(55.0, 100.0));
        assert_eq!(b.selected(), [2]);
        b.drag(&STYLE, at(65.0, 100.0));
        b.release(at(65.0, 100.0));
        b.take_dirty();
        let moved = b.drawing().items[2].bounds();
        b.undo();
        assert_eq!(b.take_dirty(), Some(moved.union(b.drawing().items[2].bounds())));
        assert_eq!(*b.drawing(), Drawing { id: b.drawing().id, ..sample() });
        assert_eq!(b.take_dirty(), None);
    }

    #[test]
    fn the_eraser_takes_strokes_whole_or_cuts_them() {
        let line = [(10.0, 50.0), (200.0, 50.0)];
        let across = [(100.0, 30.0), (100.0, 70.0)];
        let mut b = board();
        pull(&mut b, Tool::Pen, &STYLE, &line, false);
        pull(&mut b, Tool::Eraser, &STYLE, &across, false);
        assert!(b.drawing().items.is_empty());
        b.undo();
        let parts = Style { erase_parts: true, width: 20.0, ..STYLE };
        pull(&mut b, Tool::Eraser, &parts, &across, false);
        let frames: Vec<Rect> = b.drawing().items.iter().map(|i| i.frame()).collect();
        assert_eq!(frames.len(), 2);
        assert!((84.0..=88.5).contains(&frames[0].right()) && (111.5..=116.0).contains(&frames[1].left()), "{frames:?}");
        b.undo();
        assert_eq!(b.drawing().items.len(), 1);
        // Cut on a coloured shape, the line goes and the shape stays.
        let filled = Style { fill: Some(Rgba::WHITE), ..STYLE };
        pull(&mut b, Tool::Form(Form::Rect), &filled, &[(0.0, 0.0), (190.0, 90.0)], false);
        pull(&mut b, Tool::Eraser, &parts, &across, false);
        assert_eq!(b.drawing().items.len(), 3);
        b.undo();
        // Beside it, nothing happens, and there is nothing to undo.
        let changes = b.changes();
        pull(&mut b, Tool::Eraser, &parts, &[(100.0, 150.0), (150.0, 150.0)], false);
        assert_eq!(b.changes(), changes);
    }

    #[test]
    fn a_curved_stroke_is_found_where_it_is_seen() {
        let dots = [(10.0, 100.0), (100.0, 10.0), (190.0, 100.0)].map(|(x, y)| Dot { at: pos2(x, y), press: 1.0 });
        let item = Item { shape: Shape::Ink(dots.to_vec()), color: Rgba::BLACK, width: 3.0, dash: Dash::Solid, fill: None };
        assert!(item.is_at(pos2(88.75, 43.75), 4.0));
        assert!(!item.is_at(pos2(100.0, 10.0), 4.0), "the corner it bends towards");
        assert!(item.is_on_way(&[pos2(0.0, 0.0), pos2(88.75, 43.75)], 4.0));
    }

    #[test]
    fn leaving_a_move_counts_as_a_change() {
        let mut b = board();
        pull(&mut b, Tool::Line, &STYLE, &[(20.0, 20.0), (60.0, 60.0)], false);
        b.press(Tool::Select, &STYLE, at(40.0, 40.0));
        b.drag(&STYLE, at(140.0, 40.0));
        let moved = b.changes();
        b.cancel();
        assert_ne!(b.changes(), moved);
    }

    #[test]
    fn a_full_drawing_can_still_be_opened_and_its_text_changed() {
        let text = |t: &str| text_item(pos2(10.0, 10.0), 20.0, t.to_owned(), Rgba::BLACK, vec2(50.0, 20.0));
        let mut d = Drawing::new(vec2(400.0, 300.0), Paper { color: Rgba::WHITE, pattern: Pattern::Blank });
        let line = Item { shape: Shape::Line { from: pos2(20.0, 50.0), to: pos2(200.0, 50.0), heads: [false; 2] }, color: Rgba::BLACK, width: 3.0, dash: Dash::Solid, fill: None };
        d.items = std::iter::repeat_n(Arc::new(line), super::super::MAX_ITEMS - 1).collect();
        d.items.push(Arc::new(text("one")));
        let mut b = Board::new(d);
        b.write(Some(super::super::MAX_ITEMS - 1), text("other"));
        assert!(!b.full && matches!(&b.drawing().items.last().unwrap().shape, Shape::Text { text, .. } if text == "other"));
        b.write(None, text("more"));
        assert!(b.full && b.drawing().items.len() == super::super::MAX_ITEMS);
        // Cutting each line in two would be too many.
        let parts = Style { erase_parts: true, ..STYLE };
        pull(&mut b, Tool::Eraser, &parts, &[(100.0, 40.0), (100.0, 60.0)], false);
        assert!(b.drawing().items.len() <= super::super::MAX_ITEMS);
        let json = super::super::file::to_json(b.drawing(), 0.0, 0).unwrap();
        assert!(super::super::file::from_json(&json).is_ok());
        // Lines and shapes count towards the points, as they do when it is read.
        let ink = |n: usize| Item { shape: Shape::Ink(vec![Dot { at: pos2(1.0, 1.0), press: 1.0 }; n]), color: Rgba::BLACK, width: 3.0, dash: Dash::Solid, fill: None };
        let mut d = Drawing::new(vec2(400.0, 300.0), Paper { color: Rgba::WHITE, pattern: Pattern::Blank });
        d.items.push(Arc::new(ink(super::super::MAX_POINTS)));
        assert!(!d.takes(None, [&text("a")]) && d.takes(Some(0), [&text("a")]));
    }

    #[test]
    fn the_selection_moves_stretches_and_changes_as_one_step_each() {
        let mut b = board();
        pull(&mut b, Tool::Form(Form::Rect), &STYLE, &[(100.0, 100.0), (200.0, 150.0)], false);
        pull(&mut b, Tool::Line, &STYLE, &[(20.0, 20.0), (60.0, 60.0)], false);
        // Around both.
        pull(&mut b, Tool::Select, &STYLE, &[(5.0, 5.0), (250.0, 200.0)], false);
        assert_eq!(b.selected(), [0, 1]);
        for w in [5.0, 6.0, 7.0] {
            b.restyle("width", |i| i.width = w);
        }
        b.undo();
        assert_eq!(b.drawing().items[0].width, 4.0);
        // Stretch the rectangle by its corner.
        pull(&mut b, Tool::Select, &STYLE, &[(100.0, 120.0), (100.0, 120.0)], false);
        pull(&mut b, Tool::Select, &STYLE, &[(200.0, 150.0), (150.0, 200.0), (300.0, 200.0)], false);
        assert_eq!(b.drawing().items[0].frame(), Rect::from_min_max(pos2(100.0, 100.0), pos2(300.0, 200.0)));
        // Leaving a move part way puts it back.
        b.press(Tool::Select, &STYLE, at(100.0, 120.0));
        b.drag(&STYLE, at(150.0, 130.0));
        b.cancel();
        assert_eq!(b.drawing().items[0].frame().min, pos2(100.0, 100.0));
        b.arrange(true);
        assert!(matches!(b.drawing().items[1].shape, Shape::Form(..)) && b.selected() == [1]);
        let copied = b.copied();
        b.paste(&copied);
        assert_eq!((b.drawing().items.len(), b.selected()), (3, &[2][..]));
        b.clear();
        assert!(b.drawing().items.is_empty());
    }

    #[test]
    fn a_full_drawing_takes_no_more() {
        let mut b = board();
        let long = Item { shape: Shape::Ink(vec![Dot { at: pos2(1.0, 1.0), press: 1.0 }; super::super::MAX_POINTS]), color: Rgba::BLACK, width: 1.0, dash: Dash::Solid, fill: None };
        assert!(b.add(vec![Arc::new(long)]) && !b.full);
        pull(&mut b, Tool::Pen, &STYLE, &[(10.0, 10.0), (50.0, 10.0)], false);
        assert_eq!((b.drawing().items.len(), b.full), (1, true));
    }
}
