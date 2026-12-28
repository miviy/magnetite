//! Diagrams an assistant writes as text, turned into drawings that can be
//! edited in Magnetite like any other (`notes::drawing`).
//!
//! The server lays the text out and paints it before the call goes to the
//! window, which only keeps the finished file. Everything in the text is
//! bounded: names, lines between them, sizes and the picture.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use eframe::egui::{pos2, vec2, Pos2, Rect, Vec2};

use crate::model::Settings;
use crate::notes::drawing::raster::{scale_for, Layer, Letters};
use crate::notes::drawing::{session, Dash, Dot, Drawing, Form, Item, Paper, Pattern, Rgba, Shape, MAX_SIDE};

/// What `draw` without a text answers.
pub const HELP: &str = r##"Give text with one thing per line:
start: round "Start"              a shape: name, kind, label (\n breaks a line)
ok: diamond "Fits?" fill yellow
start -> ok -> done "yes"         arrows; also --, <- and <->, with a label
ok -> start "no" dashed
title "How it works"              describes the picture (a line of its own)
right                             lay out to the right (default: down)
Kinds: box (default), round, ellipse, diamond, triangle, text (label only).
After a shape or arrow: color C (its lines), fill C, width N, dashed, dotted, font N (6-120).
C: red orange yellow green teal blue purple pink gray black white, or #rrggbb.
Magnetite places the shapes. To place one yourself: at X,Y (its middle, y goes down) and size WxH.
Free lines: line 0,0 100,50 200,0 · arrow 0,0 100,50 · curve 0,0 50,40 100,0, with color, width, dashed.
paper white|clear|#rrggbb [dots|grid|lines]
A line that starts with // is skipped. The largest picture is 2400x2400.
To change a drawing, the user's own too: action=draw, path=the note, file=its picture's path as read shows it. Without text
that lists what is in it and says how to change it.
Example call: action=draw, path=Plan, text=the lines above, find=text to put it after (optional)."##;

const MAX_TEXT: usize = 60_000;
const MAX_SHAPES: usize = 300;
const MAX_ARROWS: usize = 600;
const MAX_FREE: usize = 2_000;
const MAX_POINTS: usize = 50_000;
/// Most places arrows are led around shapes through.
const MAX_BENDS: usize = 3_000;
/// Most pixels looked at to paint a drawing.
const MAX_WORK: f32 = 1.5e9;
/// Around everything.
const MARGIN: f32 = 24.0;
/// Between shapes of one layer, and between layers.
const APART: f32 = 36.0;
const STEP: f32 = 64.0;
/// How far an arrow to the same shape goes out.
const LOOP: f32 = 26.0;
pub(super) const FONT: f32 = 16.0;
const SMALL_FONT: f32 = 14.0;
/// A label is broken into lines about this wide.
const WRAP: f32 = 190.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Look {
    pub color: Option<Rgba>,
    pub fill: Option<Rgba>,
    pub width: f32,
    pub dash: Dash,
    pub font: Option<f32>,
}

impl Default for Look {
    fn default() -> Self {
        Self { color: None, fill: None, width: 2.0, dash: Dash::Solid, font: None }
    }
}

/// Something drawn already that an arrow can go to.
#[derive(Clone, Copy)]
pub(super) struct There {
    pub form: Form,
    pub frame: Rect,
}

struct Node {
    /// Drawn already.
    there: bool,
    /// `None`: only its label.
    form: Option<Form>,
    label: String,
    look: Look,
    at: Option<Pos2>,
    size: Option<Vec2>,
}

struct Arrow {
    from: usize,
    to: usize,
    heads: [bool; 2],
    label: String,
    look: Look,
}

struct Free {
    points: Vec<Pos2>,
    curve: bool,
    head: bool,
    look: Look,
}

#[derive(Default)]
pub(super) struct Plan {
    /// What is in the drawing that this is added to, by its number, and
    /// where all of it is. `None`: a new drawing.
    onto: Option<(HashMap<usize, There>, Rect)>,
    pub title: String,
    right: bool,
    pub paper: Option<Rgba>,
    pub pattern: Option<Pattern>,
    nodes: Vec<Node>,
    names: HashMap<String, usize>,
    arrows: Vec<Arrow>,
    free: Vec<Free>,
}

/// A finished drawing: its PNG file with the drawing inside, and its title.
pub struct Drawn {
    pub png: Vec<u8>,
    pub title: String,
}

/// Draw `text`, with the user's paper, sharpness and note font.
pub fn draw(text: &str, settings: &Settings) -> Result<Drawn, String> {
    let plan = read(text)?;
    let mut letters = Letters::new(crate::fonts::definitions(&settings.fonts).defs);
    let paper = Paper { color: plan.paper.or_else(|| Rgba::parse(&settings.drawing.paper)).unwrap_or(Rgba::WHITE), pattern: plan.pattern.unwrap_or_default() };
    let drawing = lay_out(&plan, paper, &mut letters)?;
    Ok(Drawn { png: paint(drawing, false, &mut letters, settings)?, title: plan.title })
}

/// The picture of `drawing` as a file, with the drawing inside.
pub(super) fn paint(mut drawing: Drawing, trim: bool, letters: &mut Letters, settings: &Settings) -> Result<Vec<u8>, String> {
    letters.measure_all(&mut drawing);
    let scale = scale_for(drawing.size, session::sharpness(&settings.drawing), usize::MAX);
    // Painting an item takes as long as the rectangle around it is large.
    let work: f32 = drawing.items.iter().map(|i| i.bounds().intersect(drawing.canvas()).area().max(0.0) * scale * scale).sum();
    if work > MAX_WORK {
        return Err("There are too many long lines in it. Draw fewer, or split it up".into());
    }
    let mut layer = Layer::new(drawing.size, scale);
    layer.draw_all(&drawing, letters, None);
    session::encode(&drawing, &layer, trim).map_err(|e| format!("The picture couldn't be made: {e}"))
}

// ---------------------------------------------------------------------------
// Reading the text
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Token {
    Word(String),
    Quoted(String),
    /// Heads at the start and at the end.
    Link([bool; 2]),
    Colon,
}

pub(super) fn tokens(line: &str) -> Result<Vec<Token>, String> {
    const LINKS: [(&str, [bool; 2]); 4] = [("<->", [true, true]), ("->", [false, true]), ("<-", [true, false]), ("--", [false, false])];
    let mut out = Vec::new();
    let mut rest = line.trim_start();
    while let Some(first) = rest.chars().next() {
        if first == '"' {
            let mut text = String::new();
            let mut chars = rest.char_indices().skip(1);
            let end = loop {
                match chars.next() {
                    None => return Err("a \" isn't closed".into()),
                    Some((i, '"')) => break i + 1,
                    Some((_, '\\')) => match chars.next() {
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, c)) => text.push(c),
                        None => return Err("a \" isn't closed".into()),
                    },
                    Some((_, c)) => text.push(c),
                }
            };
            out.push(Token::Quoted(text));
            rest = &rest[end..];
        } else if let Some((mark, heads)) = LINKS.iter().find(|(mark, _)| rest.starts_with(mark)) {
            out.push(Token::Link(*heads));
            rest = &rest[mark.len()..];
        } else if first == ':' {
            out.push(Token::Colon);
            rest = &rest[1..];
        } else {
            let end = rest.char_indices().find(|(i, c)| c.is_whitespace() || matches!(c, '"' | ':') || LINKS.iter().any(|(mark, _)| rest[*i..].starts_with(mark)));
            let end = end.map_or(rest.len(), |(i, _)| i);
            out.push(Token::Word(rest[..end].to_owned()));
            rest = &rest[end..];
        }
        rest = rest.trim_start();
    }
    Ok(out)
}

/// The lines of `text` that say something, with their place in it.
pub(super) fn lines(text: &str) -> Result<impl Iterator<Item = (usize, &str)>, String> {
    if text.len() > MAX_TEXT {
        return Err(format!("text is too long: at most {MAX_TEXT} bytes"));
    }
    Ok(text.lines().enumerate().filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with("//")))
}

fn read(text: &str) -> Result<Plan, String> {
    let mut plan = Plan::default();
    for (i, line) in lines(text)? {
        tokens(line).and_then(|t| plan.line(&t)).map_err(|why| format!("Line {}: {why}. Call draw without text for how to write it", i + 1))?;
    }
    if plan.nodes.is_empty() && plan.free.is_empty() {
        return Err("There is nothing to draw. Call draw without text for how to write it".into());
    }
    Ok(plan)
}

impl Plan {
    pub fn onto(things: HashMap<usize, There>, around: Rect) -> Self {
        Self { onto: Some((things, around)), ..Self::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.free.is_empty() && self.arrows.is_empty() && self.nodes.iter().all(|n| n.there)
    }

    pub fn line(&mut self, tokens: &[Token]) -> Result<(), String> {
        use Token::*;
        match tokens {
            [name @ (Word(_) | Quoted(_)), Colon, rest @ ..] => self.node(name, rest),
            _ if tokens.iter().any(|t| matches!(t, Link(_))) => self.link(tokens),
            [Word(w)] if w == "right" || w == "down" => {
                self.right = w == "right";
                Ok(())
            }
            [Word(w), Quoted(title)] if w == "title" => {
                self.title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                Ok(())
            }
            [Word(w), Word(color), rest @ ..] if w == "paper" => {
                self.paper = Some(if color == "clear" { Rgba([0, 0, 0, 0]) } else { tint(color, false)? });
                match rest {
                    [] => {}
                    [Word(p)] if Pattern::ALL.iter().any(|x| x.id() == p) => self.pattern = Some(Pattern::from_id(p)),
                    _ => return Err("after the paper's colour comes dots, grid or lines".into()),
                }
                Ok(())
            }
            [Word(w), rest @ ..] if matches!(w.as_str(), "line" | "arrow" | "curve") => self.free(w, rest),
            _ => Err("it isn't a shape (name: \"label\"), an arrow (a -> b), line, arrow, curve, title, paper, right or down".into()),
        }
    }

    /// The shape called `name`; a box labelled with that name if it is new.
    fn named(&mut self, name: &Token) -> Result<usize, String> {
        let (Token::Word(name) | Token::Quoted(name)) = name else { return Err("an arrow goes between two names".into()) };
        if let Some(i) = self.names.get(name) {
            return Ok(*i);
        }
        if self.nodes.len() == MAX_SHAPES {
            return Err(format!("at most {MAX_SHAPES} shapes fit"));
        }
        let mut node = Node { there: false, form: Some(Form::Rect), label: name.clone(), look: Look::default(), at: None, size: None };
        if let Some((things, _)) = self.onto.as_ref().filter(|_| name.bytes().all(|b| b.is_ascii_digit())) {
            let there = name.parse().ok().and_then(|n| things.get(&n)).ok_or_else(|| format!("there is no {name} in the drawing (names of new shapes need a letter)"))?;
            node = Node { there: true, form: Some(there.form), label: String::new(), at: Some(there.frame.center()), size: Some(there.frame.size()), ..node };
        }
        self.nodes.push(node);
        self.names.insert(name.clone(), self.nodes.len() - 1);
        Ok(self.nodes.len() - 1)
    }

    fn node(&mut self, name: &Token, mut rest: &[Token]) -> Result<(), String> {
        let at = self.named(name)?;
        let node = &mut self.nodes[at];
        while let Some(token) = rest.first() {
            match (token, rest.get(1)) {
                (Token::Quoted(label), _) => node.label = label.trim().to_owned(),
                (Token::Word(w), Some(Token::Word(v))) if w == "at" => {
                    node.at = Some(point(v)?);
                    rest = &rest[1..];
                }
                (Token::Word(w), Some(Token::Word(v))) if w == "size" => {
                    node.size = Some(size(v)?);
                    rest = &rest[1..];
                }
                (Token::Word(w), _) if w == "text" => node.form = None,
                (Token::Word(w), _) if form(w).is_some() => node.form = form(w),
                _ => {
                    rest = style(&mut node.look, rest)?;
                    continue;
                }
            }
            rest = &rest[1..];
        }
        Ok(())
    }

    fn link(&mut self, tokens: &[Token]) -> Result<(), String> {
        let mut from = self.named(&tokens[0])?;
        let mut rest = &tokens[1..];
        let first = self.arrows.len();
        while let [Token::Link(heads), to, more @ ..] = rest {
            let to = self.named(to)?;
            if self.arrows.len() == MAX_ARROWS {
                return Err(format!("at most {MAX_ARROWS} arrows fit"));
            }
            if from == to && self.arrows.iter().any(|a| a.from == from && a.to == from) {
                return Err("a shape has one arrow to itself: put both labels on it".into());
            }
            // `a <- b` is laid out as what it means, b -> a.
            let (start, end, heads) = if *heads == [true, false] { (to, from, [false, true]) } else { (from, to, *heads) };
            self.arrows.push(Arrow { from: start, to: end, heads, label: String::new(), look: Look::default() });
            // Each part of a chain may have a label of its own.
            rest = more;
            if let [Token::Quoted(label), more @ ..] = more {
                if let Some(arrow) = self.arrows.last_mut() {
                    label.trim().clone_into(&mut arrow.label);
                }
                rest = more;
            }
            from = to;
        }
        if first == self.arrows.len() {
            return Err("an arrow goes between two names".into());
        }
        let mut look = Look::default();
        while !rest.is_empty() {
            rest = style(&mut look, rest)?;
        }
        for arrow in &mut self.arrows[first..] {
            arrow.look = look;
        }
        Ok(())
    }

    fn free(&mut self, kind: &str, mut rest: &[Token]) -> Result<(), String> {
        let mut points = Vec::new();
        while let Some(p) = rest.first().and_then(|t| if let Token::Word(w) = t { point(w).ok() } else { None }) {
            points.push(p);
            rest = &rest[1..];
        }
        if points.len() < 2 {
            return Err(format!("{kind} needs two points or more, such as {kind} 0,0 100,50"));
        }
        let mut look = Look::default();
        while !rest.is_empty() {
            rest = style(&mut look, rest)?;
        }
        if self.free.len() == MAX_FREE || self.free.iter().map(|f| f.points.len()).sum::<usize>() + points.len() > MAX_POINTS {
            return Err("there are too many lines".into());
        }
        self.free.push(Free { points, curve: kind == "curve", head: kind == "arrow", look });
        Ok(())
    }
}

/// Take one part of a look off `rest`.
pub(super) fn style<'a>(look: &mut Look, rest: &'a [Token]) -> Result<&'a [Token], String> {
    let word = |t: Option<&'a Token>| if let Some(Token::Word(w)) = t { Some(w.as_str()) } else { None };
    let key = word(rest.first()).ok_or("there is something after the label that isn't known")?;
    let value = word(rest.get(1));
    let within = |range: std::ops::RangeInclusive<f32>| {
        value.and_then(number).filter(|n| range.contains(n)).ok_or_else(|| format!("{key} is a number from {} to {}", range.start(), range.end()))
    };
    match key {
        "solid" => look.dash = Dash::Solid,
        "dashed" => look.dash = Dash::Dashed,
        "dotted" => look.dash = Dash::Dotted,
        "color" => look.color = Some(tint(value.unwrap_or_default(), false)?),
        "fill" => look.fill = Some(tint(value.unwrap_or_default(), true)?),
        "width" => look.width = within(crate::notes::drawing::WIDTH)?,
        "font" => look.font = Some(within(crate::notes::drawing::TEXT_SIZE)?),
        _ => return Err(format!("\u{201c}{key}\u{201d} isn't known there")),
    }
    Ok(&rest[if matches!(key, "solid" | "dashed" | "dotted") { 1 } else { 2 }..])
}

pub(super) fn form(word: &str) -> Option<Form> {
    match word {
        "box" => Some(Form::Rect),
        "circle" => Some(Form::Ellipse),
        _ => Form::ALL.into_iter().find(|f| f.id() == word),
    }
}

fn number(s: &str) -> Option<f32> {
    s.parse().ok().filter(|n: &f32| n.is_finite())
}

/// `160x60`.
pub(super) fn size(s: &str) -> Result<Vec2, String> {
    let size = s.split_once(['x', '\u{d7}', ',']).and_then(|(w, h)| Some(vec2(number(w)?, number(h)?)));
    size.filter(|s| s.min_elem() >= 4.0 && s.max_elem() <= MAX_SIDE).ok_or_else(|| "size is written 160x60, each side from 4 to 2400".into())
}

pub(super) fn point(s: &str) -> Result<Pos2, String> {
    s.split_once(',')
        .and_then(|(x, y)| Some(pos2(number(x)?, number(y)?)))
        .filter(|p| p.x.abs() <= 5_000.0 && p.y.abs() <= 5_000.0)
        .ok_or_else(|| format!("\u{201c}{s}\u{201d} isn't a place, which is written 120,80"))
}

/// A colour by name or as #rrggbb. A name fills with a light shade of it, on
/// which a label can be read.
fn tint(s: &str, fill: bool) -> Result<Rgba, String> {
    let rgb = match s {
        "red" => [0xd4, 0x38, 0x3f],
        "orange" => [0xdd, 0x6b, 0x12],
        "yellow" => [0xc7, 0x97, 0x05],
        "green" => [0x2c, 0x8a, 0x55],
        "teal" => [0x14, 0x8c, 0x8c],
        "blue" => [0x2f, 0x6c, 0xd8],
        "purple" => [0x7a, 0x50, 0xcc],
        "pink" => [0xd1, 0x43, 0x8b],
        "gray" | "grey" => [0x6b, 0x72, 0x80],
        "black" => return Ok(Rgba::BLACK),
        "white" => return Ok(Rgba::WHITE),
        _ => return Rgba::parse(s).ok_or_else(|| format!("\u{201c}{s}\u{201d} isn't a colour: use a name such as blue, or #rrggbb")),
    };
    let [r, g, b] = if fill { rgb.map(|c: u8| 255 - (255 - c) / 5) } else { rgb };
    Ok(Rgba([r, g, b, 255]))
}

// ---------------------------------------------------------------------------
// Laying it out
// ---------------------------------------------------------------------------

/// A label in lines, and the room it takes.
struct Label {
    lines: Vec<(String, f32)>,
    size: f32,
    row: f32,
}

impl Label {
    fn new(text: &str, size: f32, wrap: f32, letters: &mut Letters) -> Self {
        let mut lines = Vec::new();
        for line in text.lines() {
            let mut now = String::new();
            for word in line.split_whitespace() {
                let longer = if now.is_empty() { word.to_owned() } else { format!("{now} {word}") };
                if !now.is_empty() && letters.measure(&longer, size).x > wrap {
                    lines.push(std::mem::replace(&mut now, word.to_owned()));
                } else {
                    now = longer;
                }
            }
            lines.push(now);
        }
        let row = letters.measure("Ag", size).y;
        let lines = lines.into_iter().map(|l| { let w = letters.measure(&l, size).x; (l, w) }).collect();
        Self { lines, size, row }
    }

    fn room(&self) -> Vec2 {
        vec2(self.lines.iter().map(|l| l.1).fold(0.0, f32::max), self.row * self.lines.len() as f32)
    }

    fn items(&self, middle: Pos2, color: Rgba) -> impl Iterator<Item = Item> + '_ {
        let top = middle.y - self.room().y / 2.0;
        self.lines.iter().enumerate().filter(|(_, l)| !l.0.is_empty()).map(move |(i, (text, width))| {
            let at = pos2(middle.x - width / 2.0, top + self.row * i as f32);
            crate::notes::drawing::board::text_item(at, self.size, text.clone(), color, vec2(*width, self.row))
        })
    }
}

/// How much larger than its label a shape is, and where in it the label is.
fn fit(form: Option<Form>) -> (Vec2, Vec2, f32) {
    match form {
        None => (vec2(1.0, 1.0), vec2(4.0, 2.0), 0.0),
        Some(Form::Rect | Form::Round) => (vec2(1.0, 1.0), vec2(28.0, 20.0), 0.0),
        Some(Form::Ellipse) => (vec2(1.35, 1.35), vec2(16.0, 14.0), 0.0),
        Some(Form::Diamond) => (vec2(1.6, 1.9), vec2(20.0, 12.0), 0.0),
        Some(Form::Triangle) => (vec2(1.9, 1.9), vec2(16.0, 12.0), 0.2),
    }
}

/// How much larger than a label on an arrow the paper behind it is.
pub(super) const BEHIND: Vec2 = vec2(8.0, 2.0);

/// The paper behind a label on an arrow.
fn behind(r: Rect, paper: Rgba) -> Item {
    Item { shape: Shape::Form(Form::Rect, r), color: paper, width: 0.5, dash: Dash::Solid, fill: Some(paper) }
}

/// Whether an item is the paper behind a label.
pub(super) fn is_behind(item: &Item) -> bool {
    matches!(item.shape, Shape::Form(Form::Rect, _)) && item.width < 1.0 && item.fill == Some(item.color)
}

/// The room `text` takes in lines of the usual length.
pub(super) fn room(text: &str, font: f32, letters: &mut Letters) -> Vec2 {
    Label::new(text, font, WRAP, letters).room()
}

/// Label `text` in the middle of a shape, in lines that fit its `size`.
pub(super) fn label(text: &str, form: Option<Form>, frame: Rect, font: f32, color: Rgba, letters: &mut Letters) -> Vec<Item> {
    let (scale, pad, low) = fit(form);
    let label = Label::new(text, font, ((frame.size() - pad) / scale).x.max(1.0), letters);
    label.items(frame.center() + vec2(0.0, frame.height() * low), color).collect()
}

/// What `plan` draws, from the back to the front. Nothing is in a canvas yet.
pub(super) fn pieces(plan: &Plan, paper: Paper, letters: &mut Letters) -> Vec<Item> {
    // On clear paper the page behind may be light or dark: gray shows on both.
    let clear = paper.color.0[3] < 128;
    let ink = if clear { Rgba([0x80, 0x84, 0x8e, 255]) } else if paper.color.is_light() { Rgba::BLACK } else { Rgba::WHITE };
    let mut labels = Vec::new();
    let mut boxes = Vec::new();
    for node in &plan.nodes {
        let (scale, pad, _) = fit(node.form);
        let mut font = node.look.font.unwrap_or(FONT);
        let label = loop {
            let wrap = node.size.map_or(WRAP * (font / FONT).max(1.0), |s| ((s - pad) / scale).x.max(1.0));
            let label = Label::new(&node.label, font, wrap, letters);
            let fits = node.size.is_none_or(|s| { let room = label.room() * scale; room.x <= s.x && room.y <= s.y });
            if fits || node.look.font.is_some() || font <= 8.0 {
                break label;
            }
            font -= 1.0;
        };
        let least = if node.form.is_some() { vec2(64.0, 40.0) } else { Vec2::ZERO };
        let size = node.size.unwrap_or_else(|| (label.room() * scale + pad).max(least));
        boxes.push(Rect::from_center_size(node.at.unwrap_or(Pos2::ZERO), size));
        labels.push(label);
    }
    let marks: Vec<Label> = plan.arrows.iter().map(|a| Label::new(&a.label, a.look.font.unwrap_or(SMALL_FONT), WRAP, letters)).collect();
    let ways = place(plan, &mut boxes, &marks);

    let (mut back, mut front) = (Vec::new(), Vec::new());
    let line = |from: Pos2, to: Pos2, heads: [bool; 2], look: &Look| Item {
        shape: Shape::Line { from, to, heads },
        color: look.color.unwrap_or(ink),
        width: look.width,
        dash: look.dash,
        fill: None,
    };
    for ((arrow, (way, spot)), mark) in plan.arrows.iter().zip(&ways).zip(&marks) {
        let outline = |i: usize| plan.nodes[i].form.unwrap_or(Form::Rect).outline(boxes[i].expand(3.0));
        let mut way = way.clone();
        if arrow.from == arrow.to {
            // A loop at a side that no layer is on.
            let r = boxes[arrow.from].expand(3.0);
            let (c, half) = (r.center(), (r.size().min_elem() / 4.0).min(14.0));
            let (out, along) = if plan.right { (vec2(0.0, -r.height() / 2.0 - LOOP), vec2(half, 0.0)) } else { (vec2(r.width() / 2.0 + LOOP, 0.0), vec2(0.0, half)) };
            let edge = |by: Vec2| meet(&outline(arrow.from), c + out + by, c + by);
            way = vec![edge(-along), c + out - along, c + out + along, edge(along)];
        } else {
            let n = way.len();
            way[0] = meet(&outline(arrow.from), way[1], way[0]);
            way[n - 1] = meet(&outline(arrow.to), way[n - 2], way[n - 1]);
        }
        let last = way.len() - 2;
        for (i, pair) in way.windows(2).enumerate() {
            back.push(line(pair[0], pair[1], [arrow.heads[0] && i == 0, arrow.heads[1] && i == last], &arrow.look));
        }
        if !arrow.label.is_empty() {
            let middle = if arrow.from != arrow.to {
                *spot
            } else if plan.right {
                way[1] + (way[2] - way[1]) / 2.0 - vec2(0.0, mark.room().y / 2.0 + 4.0)
            } else {
                way[1] + (way[2] - way[1]) / 2.0 + vec2(mark.room().x / 2.0 + 6.0, 0.0)
            };
            if !clear && arrow.from != arrow.to {
                // The line doesn't run through its label.
                front.push(behind(Rect::from_center_size(middle, mark.room() + BEHIND), paper.color));
            }
            front.extend(mark.items(middle, arrow.look.color.unwrap_or(ink)));
        }
    }
    let mut items = back;
    for ((node, r), label) in plan.nodes.iter().zip(&boxes).zip(&labels) {
        let color = node.look.color.unwrap_or(ink);
        if node.there {
            continue;
        }
        if let Some(form) = node.form {
            items.push(Item { shape: Shape::Form(form, *r), color, width: node.look.width, dash: node.look.dash, fill: node.look.fill });
        }
        let on = match node.look.fill {
            Some(fill) if node.form.is_some() && fill.0[3] >= 128 => if fill.is_light() { Rgba::BLACK } else { Rgba::WHITE },
            _ if node.form.is_none() => color,
            _ => ink,
        };
        items.extend(label.items(r.center() + vec2(0.0, r.height() * fit(node.form).2), on));
    }
    items.extend(front);
    for free in &plan.free {
        if free.curve {
            let dots = free.points.iter().map(|p| Dot { at: *p, press: 1.0 }).collect();
            items.push(Item { shape: Shape::Ink(dots), color: free.look.color.unwrap_or(ink), width: free.look.width, dash: free.look.dash, fill: None });
        } else {
            let last = free.points.len() - 2;
            items.extend(free.points.windows(2).enumerate().map(|(i, p)| line(p[0], p[1], [false, free.head && i == last], &free.look)));
        }
    }
    items
}

fn lay_out(plan: &Plan, paper: Paper, letters: &mut Letters) -> Result<Drawing, String> {
    let items = pieces(plan, paper, letters);
    let around = items.iter().fold(Rect::NOTHING, |r, i| r.union(i.bounds())).expand(MARGIN);
    let size = around.size().ceil();
    if size.max_elem() > MAX_SIDE {
        return Err(format!(
            "The drawing would be {}x{}, and at most {MAX_SIDE}x{MAX_SIDE} fits. {}",
            size.x,
            size.y,
            if plan.nodes.iter().any(|n| n.at.is_none()) { "Lay it out the other way (right or down), or split it up" } else { "Place things closer together" }
        ));
    }
    let mut drawing = Drawing::new(size, paper);
    drawing.items = items.iter().map(|i| Arc::new(i.moved(-around.min.to_vec2()))).collect();
    if !drawing.takes(None, []) {
        return Err("There is too much in the drawing. Split it up".into());
    }
    Ok(drawing)
}

/// Where the way from `outside` to `inside` meets `outline`.
fn meet(outline: &[Pos2], outside: Pos2, inside: Pos2) -> Pos2 {
    let way = inside - outside;
    let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
    let mut first = 1.0f32;
    for (i, a) in outline.iter().enumerate() {
        let side = outline[(i + 1) % outline.len()] - *a;
        let d = cross(way, side);
        if d.abs() > 1e-3 {
            let (t, u) = (cross(*a - outside, side) / d, cross(*a - outside, way) / d);
            if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
                first = first.min(t);
            }
        }
    }
    outside + way * first
}

/// Put the shapes without a place in layers along the arrows, and lead each
/// arrow from middle to middle, around what it passes. Between two layers is
/// a row for the labels of arrows, which are kept apart like shapes. Returns
/// each arrow's way and where the middle of its label goes.
fn place(plan: &Plan, boxes: &mut [Rect], marks: &[Label]) -> Vec<(Vec<Pos2>, Pos2)> {
    let free: Vec<bool> = plan.nodes.iter().map(|n| n.at.is_none()).collect();
    let n = boxes.len();
    let links: Vec<(usize, usize)> = plan.arrows.iter().map(|a| (a.from, a.to)).collect();
    let laid = |&(a, b): &(usize, usize)| a != b && free[a] && free[b];

    // Arrows that go back up a circle don't count for the layers.
    let mut out = vec![Vec::new(); n];
    for (i, (a, b)) in links.iter().enumerate().filter(|(_, l)| laid(l)) {
        out[*a].push((*b, i));
    }
    let (mut state, mut backward, mut order) = (vec![0u8; n], vec![false; links.len()], Vec::new());
    // In a circle, what the first arrow leaves comes first.
    for start in links.iter().map(|l| l.0).chain(0..n).filter(|i| free[*i]) {
        if state[start] != 0 {
            continue;
        }
        state[start] = 1;
        let mut stack = vec![(start, 0)];
        while let Some((at, next)) = stack.last_mut() {
            if let Some((to, link)) = out[*at].get(*next).copied() {
                *next += 1;
                match state[to] {
                    0 => {
                        state[to] = 1;
                        stack.push((to, 0));
                    }
                    1 => backward[link] = true,
                    _ => {}
                }
            } else {
                state[*at] = 2;
                order.push(*at);
                stack.pop();
            }
        }
    }
    let mut layer = vec![0usize; n];
    for at in order.iter().rev() {
        for (to, link) in &out[*at] {
            if !backward[*link] {
                layer[*to] = layer[*to].max(layer[*at] + 2);
            }
        }
    }

    // One place per shape, and one where an arrow passes a row: every layer
    // between its ends, and the rows in which any arrow has a label.
    let main = |v: Vec2| if plan.right { v.x } else { v.y };
    let side = |v: Vec2| if plan.right { v.y } else { v.x };
    let layers = (0..n).filter(|i| free[*i]).map(|i| layer[i] + 1).max().unwrap_or(0);
    let mut rows: Vec<Vec<usize>> = vec![Vec::new(); layers];
    let mut wide: Vec<f32> = boxes.iter().map(|b| side(b.size())).collect();
    let mut deep: Vec<f32> = boxes.iter().map(|b| main(b.size())).collect();
    for ((a, b), mark) in links.iter().zip(marks).filter(|((a, b), _)| a == b) {
        let label = if mark.lines.is_empty() { Vec2::ZERO } else { mark.room() + Vec2::splat(6.0) };
        wide[*a] += 2.0 * (LOOP + 4.0 + side(label));
        deep[*b] = deep[*b].max(main(label));
    }
    (0..n).filter(|i| free[*i]).for_each(|i| rows[layer[i]].push(i));
    // The row an arrow's label is in, near its middle.
    let label_row = |i: usize| {
        let (a, b) = links[i];
        let (top, bottom) = (layer[a].min(layer[b]), layer[a].max(layer[b]));
        (!marks[i].lines.is_empty() && laid(&(a, b))).then_some((top + (bottom - top) / 2) | 1)
    };
    let labelled: HashSet<usize> = (0..links.len()).filter_map(label_row).collect();
    let mut near: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut through: Vec<Vec<usize>> = vec![Vec::new(); links.len()];
    let mut spot: Vec<Option<usize>> = vec![None; links.len()];
    for (i, (a, b)) in links.iter().enumerate().filter(|(_, l)| laid(l)) {
        let (top, bottom) = if layer[*a] <= layer[*b] { (*a, *b) } else { (*b, *a) };
        let mut last = top;
        let passed: Vec<usize> = (layer[top] + 1..layer[bottom]).filter(|r| r % 2 == 0 || labelled.contains(r)).collect();
        if wide.len() - n + passed.len() <= MAX_BENDS {
            for r in passed {
                let bend = wide.len();
                let own = label_row(i) == Some(r);
                let room = if own { marks[i].room() + vec2(8.0, 2.0) } else { Vec2::splat(8.0) };
                if own {
                    spot[i] = Some(bend);
                }
                wide.push(side(room));
                deep.push(if own { main(room) } else { 0.0 });
                near.push(vec![last]);
                near[last].push(bend);
                rows[r].push(bend);
                through[i].push(bend);
                last = bend;
            }
        }
        near[last].push(bottom);
        near[bottom].push(last);
        if top != *a {
            through[i].reverse();
        }
    }

    // Where each is across its layer: next to what it is linked to.
    let mut across = vec![0.0f32; wide.len()];
    let gap = |a: usize, b: usize| (wide[a] + wide[b]) / 2.0 + if a >= n && b >= n { 14.0 } else { APART };
    let spread = |row: &[usize], across: &mut [f32]| {
        for pair in row.windows(2) {
            across[pair[1]] = across[pair[0]] + gap(pair[0], pair[1]);
        }
        if let (Some(first), Some(last)) = (row.first(), row.last()) {
            let middle = (across[*first] - wide[*first] / 2.0 + across[*last] + wide[*last] / 2.0) / 2.0;
            row.iter().for_each(|i| across[*i] -= middle);
        }
    };
    rows.iter().for_each(|row| spread(row, &mut across));
    let mut row_of = vec![usize::MAX; wide.len()];
    rows.iter().enumerate().for_each(|(r, row)| row.iter().for_each(|i| row_of[*i] = r));
    for pass in 0..8 {
        let down = pass % 2 == 0;
        let turn: Vec<usize> = if down { (0..layers).collect() } else { (0..layers).rev().collect() };
        for r in turn {
            let wanted = |i: usize| {
                let from: Vec<f32> = near[i].iter().filter(|j| if down { row_of[**j] < r } else { row_of[**j] > r && row_of[**j] != usize::MAX }).map(|j| across[*j]).collect();
                if from.is_empty() { across[i] } else { from.iter().sum::<f32>() / from.len() as f32 }
            };
            let wish: HashMap<usize, f32> = rows[r].iter().map(|i| (*i, wanted(*i))).collect();
            let row = &mut rows[r];
            if pass < 6 {
                row.sort_by(|a, b| wish[a].total_cmp(&wish[b]));
            }
            // As near to that as the ones beside it allow, from both ends.
            let (mut low, mut high) = (Vec::new(), vec![0.0; row.len()]);
            for (k, i) in row.iter().enumerate() {
                low.push(if k == 0 { wish[i] } else { wish[i].max(low[k - 1] + gap(row[k - 1], *i)) });
            }
            for (k, i) in row.iter().enumerate().rev() {
                high[k] = if k + 1 == row.len() { wish[i] } else { wish[i].min(high[k + 1] - gap(*i, row[k + 1])) };
            }
            for (k, i) in row.iter().enumerate() {
                across[*i] = (low[k] + high[k]) / 2.0;
            }
        }
    }

    // How far along each layer is, below what has a place of its own.
    let above = (0..n).filter(|i| !free[*i]).map(|i| boxes[i]).chain(plan.free.iter().flat_map(|f| f.points.iter().map(|p| Rect::from_min_max(*p, *p)))).chain(plan.onto.iter().map(|o| o.1)).fold(Rect::NOTHING, Rect::union);
    let from = if above.is_finite() { if plan.right { pos2(above.right() + STEP, above.center().y) } else { pos2(above.center().x, above.bottom() + STEP) } } else { Pos2::ZERO };
    let mut at = main(from.to_vec2());
    let mut place = vec![Pos2::ZERO; wide.len()];
    for (r, row) in rows.iter().enumerate() {
        let high = row.iter().map(|i| deep[*i]).fold(0.0, f32::max);
        for i in row {
            let (along, across) = (at + high / 2.0, side(from.to_vec2()) + across[*i]);
            place[*i] = if plan.right { pos2(along, across) } else { pos2(across, along) };
        }
        // A label has some of its arrow on both sides.
        at += high + if labelled.contains(&r) || labelled.contains(&(r + 1)) { STEP / 2.0 } else if r % 2 == 0 { STEP } else { 0.0 };
    }
    for i in (0..n).filter(|i| free[*i]) {
        boxes[i] = Rect::from_center_size(place[i], boxes[i].size());
    }

    // Arrows between the same two shapes run beside each other.
    let pair = |(a, b): (usize, usize)| (a.min(b), a.max(b));
    let mut many: HashMap<(usize, usize), (usize, usize)> = HashMap::new();
    links.iter().for_each(|l| many.entry(pair(*l)).or_default().1 += 1);
    links
        .iter()
        .enumerate()
        .map(|(i, &(a, b))| {
            let mut way = vec![boxes[a].center()];
            way.extend(through[i].iter().map(|i| place[*i]));
            way.push(boxes[b].center());
            let (nth, all) = many.get_mut(&pair((a, b))).map_or((0, 1), |(nth, all)| {
                *nth += 1;
                (*nth - 1, *all)
            });
            if all > 1 && through[i].is_empty() && a != b {
                let room = boxes[a].size().min_elem().min(boxes[b].size().min_elem()) * 0.7;
                let by = (nth as f32 - (all - 1) as f32 / 2.0) * (room / (all - 1) as f32).min(18.0);
                // The same side for both directions.
                let across = (boxes[a.max(b)].center() - boxes[a.min(b)].center()).normalized().rot90() * by;
                // Less at a shape that is narrow where they meet it.
                let flat = |i: usize| if matches!(plan.nodes[i].form, None | Some(Form::Rect | Form::Round)) { 1.0 } else { 0.5 };
                way[0] += across * flat(a);
                way[1] += across * flat(b);
            }
            // Without a row for it, a label is on the arrow, each at another part.
            let part = (nth + 1) as f32 / (all + 1) as f32;
            let part = if a <= b { part } else { 1.0 - part };
            let spot = spot[i].map_or_else(|| way[0] + (way[way.len() - 1] - way[0]) * part, |bend| place[bend]);
            (way, spot)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laid(text: &str) -> Drawing {
        let mut letters = Letters::new(crate::theme::builtin_fonts());
        lay_out(&read(text).unwrap(), Paper { color: Rgba::WHITE, pattern: Pattern::Blank }, &mut letters).unwrap()
    }

    fn shapes(d: &Drawing) -> Vec<Rect> {
        let r = |i: &Arc<Item>| if let Shape::Form(_, r) = i.shape { (i.width > 1.0).then_some(r) } else { None };
        d.items.iter().filter_map(r).collect()
    }

    #[test]
    fn shapes_are_placed_along_their_arrows_without_touching() {
        let text = "a -> b -> c -> d\na -> c \"skip\"\nd -> a\nb -> e\nb -> f\nf <-> d\ne -> e\n\"Long one\" -- f";
        for way in ["down", "right"] {
            let d = laid(&format!("{way}\n{text}"));
            let r = shapes(&d);
            assert_eq!(r.len(), 7);
            for (i, a) in r.iter().enumerate() {
                assert!(d.canvas().contains_rect(*a));
                assert!(r[i + 1..].iter().all(|b| !a.expand(10.0).intersects(*b)), "{way} {r:?}");
            }
            let along = |r: Rect| if way == "right" { r.center().x } else { r.center().y };
            assert!(along(r[0]) < along(r[1]) && along(r[1]) < along(r[2]) && along(r[2]) < along(r[3]));
        }
    }

    #[test]
    fn labels_cover_nothing() {
        for text in [
            "a -> b \"request\"\na -> b \"retry\"\nb -> a \"an answer\"",
            "ok: diamond \"Fits?\"\nok -> b \"if approved\"\nok -> c \"if rejected\"\nok -> d \"if nobody has answered yet\"",
            "a -> b -> c -> d\na -> d \"a rather long label on the way\"\na -> c \"another\"",
            "a -> b\na -> c\nb -> b \"retry\"\nc -> c \"again and again\"\nc -> a \"back\"",
        ] {
            for way in ["down", "right"] {
                let d = laid(&format!("{way}\n{text}"));
                let mut all: Vec<Rect> = shapes(&d);
                let labels = d.items.iter().filter_map(|i| if let Shape::Text { at, extent, .. } = i.shape { Some(Rect::from_min_size(at, extent)) } else { None });
                // Not those in the shapes.
                let labels: Vec<Rect> = labels.filter(|l| !all.iter().any(|s| s.expand(1.0).contains_rect(*l))).collect();
                assert_eq!(labels.len(), text.matches("\" ").count() + text.matches("\"\n").count() + usize::from(text.ends_with('"')) - usize::from(text.contains("Fits")));
                all.extend(labels);
                for (i, a) in all.iter().enumerate() {
                    assert!(all[i + 1..].iter().all(|b| !a.shrink(0.5).intersects(*b)), "{way}: {text}\n{all:?}");
                }
            }
        }
    }

    #[test]
    fn arrows_between_the_same_two_are_all_seen() {
        for text in ["a -> b\na -> b\nb -> a\na -- b", "a: at 0,0\nb: at 300,40\na -> b\na -> b\nb -> a\na -- b"] {
            let d = laid(text);
            let mut from: Vec<f32> = d.items.iter().filter_map(|i| if let Shape::Line { from, to, .. } = i.shape { Some(from.to_vec2() + to.to_vec2()) } else { None }).map(|v| if text.contains("at") { v.y } else { v.x }).collect();
            from.sort_by(f32::total_cmp);
            assert!(from.len() == 4 && from.windows(2).all(|p| p[1] - p[0] > 8.0), "{from:?}");
        }
    }

    #[test]
    fn a_back_arrow_is_laid_out_as_what_it_means() {
        // Nor does it matter what is described first.
        let r = shapes(&laid("b: \"B\"\na -> b -> a"));
        assert!(r[0].center().y > r[1].center().y);
        let d = laid("a -> b\nc <- b");
        let r = shapes(&d);
        assert!(r[0].center().y < r[1].center().y && r[1].center().y < r[2].center().y);
    }

    #[test]
    fn what_takes_too_long_to_paint_is_refused() {
        let zigzag: String = (0..2000).map(|i| format!("line {},0 {},2300\n", i % 100, 2300 - i % 100)).collect();
        assert!(draw(&zigzag, &Settings::default()).err().unwrap().contains("too many long lines"));
    }

    #[test]
    fn what_is_given_is_kept() {
        let d = laid("a: diamond \"Fits?\\nReally\" at 100,100 size 200x120 fill yellow color #112233 width 3 dotted\nb: text \"Note\" at 400,100\na -> b\ncurve 0,300 50,340 100,300 color red\nline 0,400 10,400 20,410");
        let Shape::Form(Form::Diamond, r) = d.items[1].shape else { panic!("{:?}", d.items[1]) };
        assert_eq!((r.size(), d.items[1].color.hex(), d.items[1].dash), (vec2(200.0, 120.0), "#112233".into(), Dash::Dotted));
        let texts: Vec<&str> = d.items.iter().filter_map(|i| if let Shape::Text { text, .. } = &i.shape { Some(text.as_str()) } else { None }).collect();
        assert_eq!(texts, ["Fits?", "Really", "Note"]);
        // The arrow ends at the shapes, not in them.
        let Shape::Line { from, heads, .. } = d.items[0].shape else { panic!() };
        assert!((from.x - r.right()).abs() < 6.0 && heads == [false, true]);
        assert_eq!(d.items.iter().filter(|i| matches!(i.shape, Shape::Line { .. })).count(), 3);
    }

    #[test]
    fn mistakes_name_their_line() {
        for (text, says) in [
            ("a -> b\na -> ", "Line 2: an arrow"),
            ("a: hexagon \"x\"", "Line 1: \u{201c}hexagon\u{201d}"),
            ("a: \"x", "Line 1: a \" isn't closed"),
            ("a: at 1e9,0", "isn't a place"),
            ("a: size 0x10", "size is written"),
            ("a: fill bluish", "isn't a colour"),
            ("line 0,0", "needs two points"),
            ("a -> b width NaN", "width is a number"),
            ("hello world", "Line 1: it isn't"),
            ("// nothing", "nothing to draw"),
        ] {
            let why = read(text).err().unwrap_or_default();
            assert!(why.contains(says), "{text}: {why}");
        }
        let many: String = (0..=MAX_SHAPES).map(|i| format!("n{i}: \"x\"\n")).collect();
        assert!(read(&many).err().unwrap().contains("at most 300 shapes"));
        let wide = Paper { color: Rgba::WHITE, pattern: Pattern::Blank };
        let far = read("a: at 0,0\nb: at 4000,0").unwrap();
        assert!(lay_out(&far, wide, &mut Letters::new(crate::theme::builtin_fonts())).unwrap_err().contains("closer together"));
    }

    #[test]
    fn a_full_plan_is_laid_out_quickly() {
        let mut text = String::new();
        for i in 0..MAX_ARROWS {
            text.push_str(&format!("n{} -> n{} \"{i}\"\n", i % 300, (i * 13 + 1) % 299));
        }
        let began = std::time::Instant::now();
        let _ = lay_out(&read(&text).unwrap(), Paper { color: Rgba::WHITE, pattern: Pattern::Blank }, &mut Letters::new(crate::theme::builtin_fonts()));
        assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
    }

    #[test]
    fn the_help_example_draws() {
        let example = "start: round \"Start\"\nok: diamond \"Fits?\" fill yellow\nstart -> ok -> done \"yes\"\nok -> start \"no\" dashed\ntitle \"How it works\"\nright\npaper white grid";
        let drawn = draw(example, &Settings::default()).unwrap();
        assert_eq!(drawn.title, "How it works");
        let opened = crate::notes::drawing::file::read(&drawn.png).unwrap().unwrap();
        assert!(!opened.changed && opened.drawing.items.len() > 8);
    }
}
