//! Changing a drawing that is in a note, one the user made too. The
//! assistant is told what is in it, by number, and says what to change
//! (`draw`'s own lines add to it). What it doesn't name stays as it is,
//! every pen stroke included.
//!
//! A changed drawing is a new file that the note then shows. The one before
//! stays, since an earlier version of the note leads to it: a drawing has no
//! history of its own.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use eframe::egui::{Pos2, Rect, Vec2};

use super::draw::{self, Drawn, Look, Plan, There, Token};
use super::pictures::picture_in;
use crate::model::Settings;
use crate::notes::drawing::file::{self, Opened};
use crate::notes::drawing::raster::Letters;
use crate::notes::drawing::{Dash, Drawing, Form, Item, Paper, Rgba, Shape, MAX_SIDE};
use crate::notes::images::{attach, links};
use crate::notes::markdown;

/// Said when the drawing isn't the one the assistant looked at.
pub const STALE: &str = "version must be the one that draw with file and without text shows for the drawing as it is now: the numbers go by it. Nothing was changed";

const HELP: &str = r##"To change it, call draw again with path, file, version and text, one change per line, by the numbers above:
remove 3 5-9
move 4 by 20,-10                  or: move 4 to 120,80 (its middle)
4: "New words" fill yellow        also color, fill none, width, solid, dashed, dotted, font, size WxH, box, round, ellipse, diamond, triangle
front 4                           or back 4
paper white grid                  title "..." describes the picture
A shape takes the words in it and the ends of arrows at it along, and an arrow its label. Removing a shape leaves its arrows,
so name those too. Anything else is drawn as in a new drawing, on top:
new: round "New" at 300,80        without a place it goes below the rest
4 -> new "yes"                    arrows can go to the numbers
Leave out what stays as it is."##;

/// Rows of a listing.
const MOST_ROWS: usize = 300;
/// How far the end of an arrow is from the shape it belongs to, at most.
const TOUCH: f32 = 8.0;
const MARGIN: f32 = 24.0;

/// The drawing in the picture at `rel` in the notes folder.
pub fn open(root: &Path, rel: &str) -> Result<Opened, String> {
    let cannot = |why: String| format!("{rel} can't be changed: {why}");
    let path = picture_in(&root.join(rel), std::iter::once(root), None, "the notes folder. file is its path as read shows it").map_err(cannot)?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(attach::open_image(&path).map_err(|e| cannot(e.to_string()))?, attach::MAX_IMAGE_BYTES), &mut bytes)
        .map_err(|e| cannot(e.to_string()))?;
    let opened = file::read(&bytes).map_err(|e| cannot(e.to_string()))?;
    let opened = opened.ok_or_else(|| cannot("it is a picture, not a drawing made in Magnetite".into()))?;
    if opened.changed {
        return Err(cannot("another app changed the picture, which doesn't show what was drawn any more. The user can open and save it in Magnetite first".into()));
    }
    Ok(opened)
}

/// Changes when anything in the drawing does.
pub fn version(d: &Drawing) -> String {
    let json = file::to_json(d, 0.0, 0).unwrap_or_default();
    super::tools::version_of(&String::from_utf8_lossy(&json))
}

/// What is in it, by number, and how to change it.
pub fn list(rel: &str, opened: &Opened, settings: &Settings) -> String {
    items(rel, opened, settings) + HELP
}

/// What is in it, by number.
pub fn items(rel: &str, opened: &Opened, settings: &Settings) -> String {
    let mut d = opened.drawing.clone();
    letters(settings).measure_all(&mut d);
    let mut out = format!("Drawing {rel}, version {}\nCanvas {}x{}, paper {} {}", version(&d), num(d.size.x), num(d.size.y), d.paper.color.hex(), d.paper.pattern.id());
    let shown = d.shown(settings.drawing.trim);
    if shown != d.canvas() {
        out.push_str(&format!(". The picture shows {} to {} of it", at(shown.min), at(shown.max)));
    }
    out.push_str(". From the back to the front:\n");
    for (i, item) in d.items.iter().enumerate().take(MOST_ROWS) {
        if draw::is_behind(item) {
            out.push_str(&format!("{}: paper behind a label at {}\n", i + 1, at(item.frame().center())));
            continue;
        }
        out.push_str(&format!("{}: {}\n", i + 1, row(item)));
    }
    if d.items.len() > MOST_ROWS {
        out.push_str(&format!("(and {} more, up to number {})\n", d.items.len() - MOST_ROWS, d.items.len()));
    }
    out
}

fn num(v: f32) -> String {
    format!("{}", (v * 10.0).round() / 10.0)
}

fn at(p: Pos2) -> String {
    format!("{},{}", num(p.x), num(p.y))
}

fn row(item: &Item) -> String {
    let frame = item.frame();
    let place = format!("at {} size {}x{}", at(frame.center()), num(frame.width()), num(frame.height()));
    let mut out = match &item.shape {
        Shape::Ink(dots) => format!("pen stroke {place}, {} points", dots.len()),
        Shape::Line { from, to, heads } => {
            let kind = match heads {
                [false, false] => "line",
                [true, true] => "arrow both ways",
                _ => "arrow",
            };
            let (from, to) = if *heads == [true, false] { (to, from) } else { (from, to) };
            format!("{kind} {} {}", at(*from), at(*to))
        }
        Shape::Form(Form::Rect, _) => format!("box {place}"),
        Shape::Form(form, _) => format!("{} {place}", form.id()),
        Shape::Text { size, text, .. } => {
            let text = text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
            format!("text \"{text}\" at {} font {}", at(frame.center()), num(*size))
        }
    };
    out.push_str(&format!(" color {}", item.color.hex()));
    if !matches!(item.shape, Shape::Text { .. }) {
        out.push_str(&format!(" width {}", num(item.width)));
    }
    if item.dash != Dash::Solid {
        out.push_str(&format!(" {}", item.dash.id()));
    }
    if let Some(fill) = item.fill {
        out.push_str(&format!(" fill {}", fill.hex()));
    }
    out
}

fn letters(settings: &Settings) -> Letters {
    Letters::new(crate::fonts::definitions(&settings.fonts).defs)
}

/// An item, and whether the call touched it. Its number is its place in
/// `Work::items`, which nothing changes; `order` is what is on top of what.
struct Work {
    items: Vec<Option<Item>>,
    /// The words that took the place of those in a shape.
    words: HashMap<usize, Vec<Item>>,
    order: Vec<usize>,
    touched: HashSet<usize>,
}

/// The drawing with what `text` says changed.
pub fn change(old: Opened, text: &str, settings: &Settings) -> Result<Drawn, String> {
    let mut letters = letters(settings);
    let mut drawing = old.drawing;
    letters.measure_all(&mut drawing);
    let mut work = Work {
        order: (0..drawing.items.len()).collect(),
        items: drawing.items.iter().map(|i| Some((**i).clone())).collect(),
        words: HashMap::new(),
        touched: HashSet::new(),
    };
    let wrong = |line: usize, why: String| format!("Line {}: {why}. Nothing was changed", line + 1);
    // Changes first, then what is new: an arrow goes to where a shape is now.
    let mut new = Vec::new();
    for (i, line) in draw::lines(text)? {
        let tokens = draw::tokens(line).map_err(|why| wrong(i, why))?;
        if !work.line(&tokens, &mut letters).map_err(|why| wrong(i, why))? {
            new.push((i, tokens));
        }
    }
    let things = work.items.iter().enumerate().filter_map(|(i, item)| {
        let item = item.as_ref()?;
        let form = if let Shape::Form(form, _) = item.shape { form } else { Form::Rect };
        let frame = item.frame();
        Some((i + 1, There { form, frame: Rect::from_center_size(frame.center(), frame.size().max(Vec2::splat(4.0))) }))
    });
    let around = work.all().map(|(_, i)| i.frame()).fold(Rect::NOTHING, Rect::union);
    let mut plan = Plan::onto(things.collect(), around);
    for (i, tokens) in new {
        plan.line(&tokens).map_err(|why| wrong(i, why))?;
    }
    let paper = Paper { color: plan.paper.unwrap_or(drawing.paper.color), pattern: plan.pattern.unwrap_or(drawing.paper.pattern) };
    // The paper behind labels stays paper.
    for item in work.items.iter_mut().flatten().filter(|i| draw::is_behind(i) && i.color == drawing.paper.color) {
        (item.color, item.fill) = (paper.color, Some(paper.color));
    }
    let added = if plan.is_empty() { Vec::new() } else { draw::pieces(&plan, paper, &mut letters) };

    // The canvas grows for what was moved or added, never for what was past
    // its edge before.
    let mut canvas = drawing.canvas();
    let moved = work.all().filter(|(i, _)| work.touched.contains(i)).map(|(_, item)| item);
    for bounds in moved.chain(&added).map(Item::bounds) {
        if !canvas.contains_rect(bounds) {
            canvas = canvas.union(bounds.expand(MARGIN));
        }
    }
    let size = canvas.size().ceil();
    if size.max_elem() > MAX_SIDE {
        return Err(format!("The drawing would be {}x{}, and at most {MAX_SIDE}x{MAX_SIDE} fits. Nothing was changed", size.x, size.y));
    }
    let by = -canvas.min.to_vec2();
    let place = |item: &Item| Arc::new(if by == Vec2::ZERO { item.clone() } else { item.moved(by) });
    let mut result = Drawing::new(size, paper);
    result.items = work.all().map(|(_, item)| place(item)).chain(added.iter().map(place)).collect();
    if result.items.is_empty() {
        return Err("Nothing would be left in the drawing. To take it out of the note, edit its line there. Nothing was changed".into());
    }
    if !result.takes(None, []) {
        return Err("There is too much in the drawing. Nothing was changed".into());
    }
    Ok(Drawn { png: draw::paint(result, settings.drawing.trim, &mut letters, settings)?, title: plan.title })
}

impl Work {
    /// All there is, from the back to the front, with the number it goes by.
    fn all(&self) -> impl Iterator<Item = (usize, &Item)> {
        self.order.iter().flat_map(|i| {
            let words = self.words.get(i).into_iter().flatten();
            self.items[*i].iter().chain(words).map(move |item| (*i, item))
        })
    }

    fn number(&self, word: &str) -> Result<usize, String> {
        let n: usize = word.parse().map_err(|_| format!("\u{201c}{word}\u{201d} isn't a number of something in the drawing"))?;
        match n.checked_sub(1).and_then(|i| self.items.get(i)) {
            Some(Some(_)) => Ok(n - 1),
            Some(None) => Err(format!("{n} was removed already, maybe with the shape it was in")),
            None => Err(format!("there is no {n} in the drawing")),
        }
    }

    /// `3 5-9`, up to the first word that isn't a number.
    fn numbers<'t>(&self, mut rest: &'t [Token]) -> Result<(Vec<usize>, &'t [Token]), String> {
        let mut all = Vec::new();
        while let Some(Token::Word(w)) = rest.first().filter(|t| matches!(t, Token::Word(w) if w.starts_with(|c: char| c.is_ascii_digit()))) {
            for part in w.split(',').filter(|p| !p.is_empty()) {
                match part.split_once('-') {
                    // A row of numbers skips what went with a shape before it.
                    Some((from, to)) => {
                        let one = |s: &str| s.parse::<usize>().ok().filter(|n| (1..=self.items.len()).contains(n)).ok_or_else(|| format!("there is no {s} in the drawing"));
                        all.extend((one(from)? - 1..one(to)?).filter(|i| self.items[*i].is_some()));
                    }
                    None => all.push(self.number(part)?),
                }
            }
            rest = &rest[1..];
        }
        let mut seen = HashSet::new();
        all.retain(|i| seen.insert(*i));
        if all.is_empty() { Err("say which, by number, such as 3 5-9".into()) } else { Ok((all, rest)) }
    }

    /// The words in the shape `i`: on top of it, their middle in it, and in
    /// no smaller shape there.
    fn words_in(&self, i: usize) -> Vec<usize> {
        let frame = |i: usize| match self.items[i].as_ref().map(|item| (&item.shape, item.frame())) {
            Some((Shape::Form(..), frame)) => Some(frame),
            _ => None,
        };
        let Some(outer) = frame(i) else { return Vec::new() };
        let above = |i: usize| self.order.iter().position(|o| *o == i).unwrap_or(0);
        let is_text = |j: &usize| matches!(self.items[*j].as_ref().map(|item| &item.shape), Some(Shape::Text { .. }));
        self.order[above(i)..].iter().copied().filter(is_text).filter(|j| {
            let Some(middle) = self.items[*j].as_ref().map(|item| item.frame().center()) else { return false };
            let inner = |k: &usize| frame(*k).is_some_and(|f| *k != i && f.area() < outer.area() && f.contains(middle));
            outer.contains(middle) && !self.order.iter().any(inner)
        }).collect()
    }

    /// The labels on the line `i`: the paper behind one, or a text by
    /// itself. With how far along the line each is.
    fn labels_on(&self, i: usize) -> Vec<(usize, f32)> {
        let Some(Some(Item { shape: Shape::Line { from, to, .. }, .. })) = self.items.get(i) else { return Vec::new() };
        let way = *to - *from;
        let along = |p: Pos2| {
            let t = ((p - *from).dot(way) / way.length_sq().max(0.01)).clamp(0.0, 1.0);
            ((*from + way * t).distance(p) <= TOUCH).then_some(t)
        };
        let loose = |item: &Item| matches!(item.shape, Shape::Text { .. }) && {
            let middle = item.frame().center();
            !self.items.iter().flatten().any(|o| matches!(o.shape, Shape::Form(..)) && o.frame().contains(middle))
        };
        self.items.iter().enumerate().filter_map(|(j, item)| {
            let item = item.as_ref()?;
            let t = along(item.frame().center())?;
            (draw::is_behind(item) || loose(item)).then_some((j, t))
        }).collect()
    }

    /// The paper behind the text `i`.
    fn behind(&self, i: usize) -> Option<usize> {
        let text = self.items[i].as_ref().filter(|t| matches!(t.shape, Shape::Text { .. }))?.frame().center();
        self.items.iter().position(|item| item.as_ref().is_some_and(|item| draw::is_behind(item) && item.frame().contains(text)))
    }

    /// What goes where `which` go: words in a shape, the label of an arrow.
    fn with_theirs(&self, which: &[usize]) -> HashSet<usize> {
        let mut all: HashSet<usize> = which.iter().copied().collect();
        for i in which {
            let theirs = self.labels_on(*i).into_iter().map(|(j, _)| j).chain(self.behind(*i)).chain([*i]);
            for j in theirs {
                all.insert(j);
                all.extend(self.words_in(j));
            }
        }
        all
    }

    /// Whether the line changes something that is there. Others add to it.
    fn line(&mut self, tokens: &[Token], letters: &mut Letters) -> Result<bool, String> {
        use Token::{Colon, Word};
        match tokens {
            [Word(n), Colon, rest @ ..] if n.bytes().all(|b| b.is_ascii_digit()) => {
                let i = self.number(n)?;
                self.look(i, rest, letters)?;
            }
            [_, Colon, ..] => return Ok(false),
            [Word(w), rest @ ..] if w == "remove" => {
                let (which, rest) = self.numbers(rest)?;
                nothing_after(rest)?;
                for i in self.with_theirs(&which) {
                    self.words.remove(&i);
                    self.items[i] = None;
                }
            }
            [Word(w), rest @ ..] if w == "move" => {
                let (which, rest) = self.numbers(rest)?;
                let by = match rest {
                    [Word(w), Word(by)] if w == "by" => draw::point(by)?.to_vec2(),
                    [Word(w), Word(to)] if w == "to" => {
                        let all = which.iter().filter_map(|i| self.items[*i].as_ref()).map(Item::frame).fold(Rect::NOTHING, Rect::union);
                        draw::point(to)? - all.center()
                    }
                    _ => return Err("after the numbers comes by 20,-10 or to 120,80".into()),
                };
                self.shift(&which, by);
            }
            [Word(w), rest @ ..] if w == "front" || w == "back" => {
                let (which, rest) = self.numbers(rest)?;
                nothing_after(rest)?;
                let which = self.with_theirs(&which);
                let (moved, stay): (Vec<usize>, Vec<usize>) = self.order.iter().partition(|i| which.contains(i));
                self.order = if w == "front" { [stay, moved].concat() } else { [moved, stay].concat() };
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Move `which` with the words in them, and the ends of lines at them.
    fn shift(&mut self, which: &[usize], by: Vec2) {
        // Not what only comes of a place being told in tenths.
        if by.abs().max_elem() < 0.1 {
            return;
        }
        let all = self.with_theirs(which);
        let shapes: Vec<(Form, Rect)> = which.iter().filter_map(|i| match self.items[*i].as_ref()?.shape {
            Shape::Form(form, r) => Some((form, r)),
            _ => None,
        }).collect();
        self.ends_at(&shapes, &all, |_| by);
        all.into_iter().for_each(|i| self.nudge(i, by));
    }

    /// Move one item, and only the new words that are in it with it.
    fn nudge(&mut self, i: usize, by: Vec2) {
        for item in self.items[i].iter_mut().chain(self.words.get_mut(&i).into_iter().flatten()) {
            *item = item.moved(by);
        }
        self.touched.insert(i);
    }

    /// Move the ends of lines that are at one of `shapes`, by what `by` says
    /// for the place on its outline, and the labels on them. Not those of
    /// `but`, which are moved whole.
    fn ends_at(&mut self, shapes: &[(Form, Rect)], but: &HashSet<usize>, by: impl Fn(Pos2) -> Vec2) {
        for i in (0..self.items.len()).filter(|i| !but.contains(i)) {
            let Some(Item { shape: Shape::Line { from, to, .. }, .. }) = &self.items[i] else { continue };
            let moves = [*from, *to].map(|end| shapes.iter().find_map(|(form, r)| at_edge(*form, *r, end)).map_or(Vec2::ZERO, &by));
            if moves == [Vec2::ZERO; 2] {
                continue;
            }
            for (label, t) in self.labels_on(i) {
                let by = moves[0] * (1.0 - t) + moves[1] * t;
                for j in self.with_theirs(&[label]).into_iter().filter(|j| !but.contains(j)) {
                    self.nudge(j, by);
                }
            }
            if let Some(Item { shape: Shape::Line { from, to, .. }, .. }) = &mut self.items[i] {
                *from += moves[0];
                *to += moves[1];
            }
            self.touched.insert(i);
        }
    }

    /// `4: "New words" fill yellow at 10,20`.
    fn look(&mut self, mut i: usize, mut rest: &[Token], letters: &mut Letters) -> Result<(), String> {
        if rest.is_empty() {
            return Err("say what to change about it, such as fill yellow".into());
        }
        let (mut words, mut middle, mut size, mut form) = (None, None, None, None);
        let (mut look, mut said, mut no_fill) = (Look::default(), HashSet::new(), false);
        while let Some(token) = rest.first() {
            match (token, rest.get(1)) {
                (Token::Quoted(text), _) => words = Some(text.trim()),
                (Token::Word(w), Some(Token::Word(v))) if w == "at" => {
                    middle = Some(draw::point(v)?);
                    rest = &rest[1..];
                }
                (Token::Word(w), Some(Token::Word(v))) if w == "size" => {
                    size = Some(draw::size(v)?);
                    rest = &rest[1..];
                }
                (Token::Word(w), Some(Token::Word(v))) if w == "fill" && v == "none" => {
                    no_fill = true;
                    rest = &rest[1..];
                }
                (Token::Word(w), _) if draw::form(w).is_some() => form = draw::form(w),
                (Token::Word(w), _) => {
                    rest = draw::style(&mut look, rest)?;
                    said.insert(if matches!(w.as_str(), "solid" | "dashed" | "dotted") { "dash" } else { w.as_str() });
                    continue;
                }
                _ => return Err("it isn't known what that changes".into()),
            }
            rest = &rest[1..];
        }
        // New words on an arrow need other room on the paper behind them.
        let mut ink = None;
        if words.is_some() || look.font.is_some() {
            if let Some(behind) = self.behind(i) {
                (i, ink) = (behind, look.color.take());
            }
        }
        let inside = self.words_in(i);
        let Some(mut item) = self.items[i].clone() else { return Ok(()) };
        let old = item.frame();
        if let Some(color) = look.color {
            item.color = color;
        }
        if said.contains("width") {
            item.width = look.width;
        }
        if said.contains("dash") {
            item.dash = look.dash;
        }
        match &mut item.shape {
            Shape::Form(now, _) => {
                *now = form.unwrap_or(*now);
                if no_fill || look.fill.is_some() {
                    item.fill = look.fill;
                }
            }
            _ if form.is_some() || no_fill || look.fill.is_some() => return Err("only a shape has a form and a fill".into()),
            Shape::Text { at, size, text, extent } => {
                *size = look.font.unwrap_or(*size);
                if let Some(new) = words.filter(|w| !w.is_empty()) {
                    new.clone_into(text);
                }
                let middle = *at + *extent / 2.0;
                *extent = letters.measure(text, *size);
                *at = middle - *extent / 2.0;
            }
            _ if words.is_some() || look.font.is_some() => return Err("only a shape and text have words".into()),
            _ => {}
        }
        let was: Vec<Item> = {
            let mut was: Vec<&Item> = inside.iter().filter_map(|j| self.items[*j].as_ref()).chain(self.words.get(&i).into_iter().flatten()).collect();
            was.sort_by(|a, b| a.frame().top().total_cmp(&b.frame().top()));
            was.into_iter().cloned().collect()
        };
        let lines = was.iter().filter_map(|t| if let Shape::Text { text, size, .. } = &t.shape { Some((text.as_str(), *size)) } else { None });
        let (lines, sizes): (Vec<&str>, Vec<f32>) = lines.unzip();
        let text = words.map_or_else(|| lines.join("\n"), str::to_owned);
        let font = look.font.or(sizes.first().copied()).unwrap_or(draw::FONT);
        if draw::is_behind(&item) && (words.is_some() || look.font.is_some()) {
            size = Some(draw::room(&text, font, letters) + draw::BEHIND);
        }
        if let (Some(size), Shape::Text { .. }) = (size, &item.shape) {
            return Err(format!("the size of text is its font, not {}x{}", size.x, size.y));
        }
        if let Some(size) = size {
            if let Shape::Form(form, _) = item.shape {
                let by = size / old.size().max(Vec2::splat(1.0));
                self.ends_at(&[(form, old)], &HashSet::new(), |edge| (edge - old.center()) * by - (edge - old.center()));
            }
            item = item.stretched(old, Rect::from_center_size(old.center(), size));
        }
        let frame = item.frame();
        self.items[i] = Some(item.clone());
        self.touched.insert(i);
        if let Shape::Form(form, _) = item.shape {
            // Words that could be read on what was behind them may not be on a new fill.
            let on = |fill: Rgba| if fill.is_light() { Rgba::BLACK } else { Rgba::WHITE };
            let color = ink.or(look.fill.filter(|f| f.0[3] >= 128).map(on));
            if words.is_some() || look.font.is_some() {
                let color = color.or(was.first().map(|t| t.color)).unwrap_or_else(|| item.fill.map_or(Rgba::BLACK, on));
                inside.iter().for_each(|j| self.items[*j] = None);
                let form = (!draw::is_behind(&item)).then_some(form);
                let label = if text.is_empty() { Vec::new() } else { draw::label(&text, form, frame, font, color, letters) };
                self.words.insert(i, label);
            } else {
                // They keep their place in the shape, and their numbers.
                let keep = |word: &mut Item| {
                    word.color = color.unwrap_or(word.color);
                    let from = word.frame().center() - old.center();
                    *word = word.moved(from * (frame.size() / old.size().max(Vec2::splat(1.0))) - from);
                };
                inside.iter().for_each(|j| if let Some(word) = self.items[*j].as_mut() { keep(word) });
                self.words.get_mut(&i).into_iter().flatten().for_each(keep);
            }
        }
        if let Some(middle) = middle {
            self.shift(&[i], middle - frame.center());
        }
        Ok(())
    }
}

fn nothing_after(rest: &[Token]) -> Result<(), String> {
    if rest.is_empty() { Ok(()) } else { Err("there is something after the numbers that isn't known".into()) }
}

/// Where on the outline of a shape the end `p` of a line is, if it is there.
fn at_edge(form: Form, r: Rect, p: Pos2) -> Option<Pos2> {
    let outline = form.outline(r);
    let nearest = outline.iter().enumerate().map(|(i, a)| {
        let side = outline[(i + 1) % outline.len()] - *a;
        let t = if side.length_sq() > 0.0 { ((p - *a).dot(side) / side.length_sq()).clamp(0.0, 1.0) } else { 0.0 };
        *a + side * t
    });
    nearest.min_by(|a, b| a.distance(p).total_cmp(&b.distance(p))).filter(|q| q.distance(p) <= TOUCH)
}

/// `text`, a part of the note `rel`, with the drawing at `dest` wherever the
/// one in `old` was. It shows as large as before, for its size.
pub fn relink(text: &str, rel: &str, old: &str, dest: &str, title: Option<&str>, larger: f32) -> Result<String, String> {
    let mut edits = Vec::new();
    for image in markdown::images(text) {
        let raw = &text[image.dest.clone()];
        let Some(links::Destination { target: links::Target::Relative(to), .. }) = links::parse_destination(raw) else { continue };
        if links::resolve(rel, &to).rel().as_deref() != Some(old) {
            continue;
        }
        let cell = links::in_cell(text, image.markup.start);
        let (alt, mut shown) = links::read_alt(&text[image.alt.clone()], cell);
        shown.width = shown.width.map(|w| (w * larger).clamp(f32::from(*links::WIDTHS.start()), f32::from(*links::WIDTHS.end())));
        edits.push((image.alt.clone(), links::write_alt(title.unwrap_or(alt), shown, cell)));
        edits.push((image.dest.clone(), dest.to_owned()));
    }
    if edits.is_empty() {
        return Err(format!("The note doesn't show {old} there. Give path the note that does, and file as read shows it. Nothing was changed"));
    }
    edits.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    let mut new = text.to_owned();
    for (range, with) in edits {
        new.replace_range(range, &with);
    }
    Ok(new)
}

/// A name for the changed drawing: that of the one at `old`, without the
/// number an earlier change gave it. A free one is found from there.
pub fn next_name(root: &Path, old: &str) -> String {
    let (folder, name) = old.rsplit_once('/').unwrap_or(("", old));
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let first = stem.rsplit_once(' ').filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())).map(|(first, _)| first);
    let first = first.filter(|f| root.join(folder).join(format!("{f}.png")).exists());
    format!("{}.png", first.unwrap_or(stem))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(text: &str) -> Opened {
        opened(&draw::draw(text, &Settings::default()).unwrap().png)
    }

    fn opened(png: &[u8]) -> Opened {
        let mut o = file::read(png).unwrap().unwrap();
        letters(&Settings::default()).measure_all(&mut o.drawing);
        o
    }

    fn changed(old: &Opened, text: &str) -> Opened {
        let old = Opened { drawing: old.drawing.clone(), shown: old.shown, changed: false };
        opened(&change(old, text, &Settings::default()).unwrap_or_else(|e| panic!("{text}: {e}")).png)
    }

    fn refused(old: &Opened, text: &str) -> String {
        let old = Opened { drawing: old.drawing.clone(), shown: old.shown, changed: false };
        change(old, text, &Settings::default()).err().unwrap_or_else(|| panic!("{text}"))
    }

    fn rows(o: &Opened) -> Vec<String> {
        o.drawing.items.iter().map(|i| row(i)).collect()
    }

    fn frame(o: &Opened, n: usize) -> Rect {
        o.drawing.items[n - 1].frame()
    }

    /// Whether the numbers of the shapes and lines are as this expects.
    fn chart() -> Opened {
        let o = drawn("a: \"One\" at 100,60\nb: \"Two\" at 400,60\na -> b\nline 20,200 200,240");
        let kinds: Vec<String> = rows(&o).iter().map(|r| r.split(' ').next().unwrap().to_owned()).collect();
        assert_eq!(kinds, ["arrow", "box", "text", "box", "text", "line"], "{:?}", rows(&o));
        o
    }

    #[test]
    fn what_is_in_a_drawing_is_listed_as_draw_writes_it() {
        let o = chart();
        let said = list("Plan.assets/a.png", &o, &Settings::default());
        assert!(said.starts_with(&format!("Drawing Plan.assets/a.png, version {}\nCanvas ", version(&o.drawing))), "{said}");
        assert!(said.contains("\n3: text \"One\" at ") && said.contains("remove 3 5-9"), "{said}");
        // Its rows are understood as they stand.
        let again = rows(&o).iter().enumerate().map(|(i, row)| {
            let row = row.strip_prefix("arrow ").or_else(|| row.strip_prefix("line ")).map(|r| r.split_once(" color").unwrap().1).map_or_else(|| row.strip_prefix("text ").unwrap_or(row).to_owned(), |r| format!("color{r}"));
            format!("{}: {row}\n", i + 1)
        }).collect::<String>();
        assert_eq!(rows(&changed(&o, &again)), rows(&o));
        // Its words stay the ones they were with another fill or size.
        let n = rows(&changed(&o, "2: fill black size 200x40\n3: \"Once\" font 20"));
        assert!(n[2].starts_with("text \"Once\" at 105,45") && n[2].ends_with(" font 20 color #ffffff"), "{n:?}");
    }

    #[test]
    fn a_change_leaves_the_rest_as_it_is() {
        let o = chart();
        let was = rows(&o);
        let n = changed(&o, "6: color red dashed width 4");
        let now = rows(&n);
        assert!(now[5].starts_with("line ") && now[5].ends_with(" width 4 dashed") && !now[5].contains("#1f1f24"), "{now:?}");
        assert_eq!(now[..5], was[..5]);
        assert_eq!(n.drawing.size, o.drawing.size);
        assert_ne!(version(&n.drawing), version(&o.drawing));
        assert_ne!(n.drawing.id, o.drawing.id, "a drawing of its own");
        // Pen strokes come through to the last point.
        let mut ink = o.drawing.clone();
        let dots = (0..40).map(|i| crate::notes::drawing::Dot { at: Pos2::new(30.0 + i as f32, 150.0), press: (i * 5) as f32 / 255.0 }).collect();
        ink.items.push(Arc::new(Item { color: Rgba::BLACK, fill: None, width: 3.0, dash: Dash::Solid, shape: Shape::Ink(dots) }));
        let o = Opened { drawing: ink, shown: 400.0, changed: false };
        assert!(rows(&o)[6].starts_with("pen stroke at "));
        assert_eq!(changed(&o, "remove 6").drawing.items[5].shape, o.drawing.items[6].shape);
    }

    #[test]
    fn a_shape_takes_its_words_and_arrows_along() {
        let o = chart();
        let n = changed(&o, "move 4 by 60,100");
        let by = Vec2::new(60.0, 100.0);
        assert!((frame(&n, 4).center() - frame(&o, 4).center() - by).length() < 0.1);
        assert!((frame(&n, 5).center() - frame(&o, 5).center() - by).length() < 0.1);
        assert_eq!((frame(&n, 2), frame(&n, 3)), (frame(&o, 2), frame(&o, 3)));
        let end = |o: &Opened| if let Shape::Line { from, to, .. } = o.drawing.items[0].shape { (from, to) } else { panic!() };
        assert!(end(&n).0 == end(&o).0 && (end(&n).1 - end(&o).1 - by).length() < 0.1);
        // Removed, the words go with it; other things keep their numbers.
        let n = changed(&o, "remove 2\n4: \"Second\" fill #101010 size 220x80");
        assert_eq!(n.drawing.items.len(), 4);
        let said = rows(&n);
        assert!(said[1].starts_with("box ") && said[1].contains(" size 220x80 ") && said[1].ends_with(" fill #101010"), "{said:?}");
        assert!(said[2].starts_with("text \"Second\"") && said[2].ends_with("color #ffffff"), "readable on the new fill: {said:?}");
        assert!((frame(&n, 3).center() - frame(&n, 2).center()).length() < 2.0);
        // An arrow still ends at a shape that grew.
        assert!((end(&n).1.x - frame(&n, 2).left()).abs() <= TOUCH + 1.0, "{said:?}");
        // Words set in one call and moved in the same.
        let n = changed(&o, "4: \"New\"\nmove 4 to 300,300\nfront 2");
        let said = rows(&n);
        assert!(said[1].starts_with("box at 300,300 ") && said[2].starts_with("text \"New\" at 300,300") && said[5].starts_with("text \"One\""), "{said:?}");
    }

    #[test]
    fn an_arrow_takes_its_label_along() {
        let o = drawn("a: at 100,60\nb: at 400,60\na -> b \"yes\"");
        let n = |what: &str| 1 + rows(&o).iter().position(|r| r.contains(what)).unwrap();
        let (label, b) = (n("\"yes\""), n("text \"b\"") - 1);
        assert!(list("x", &o, &Settings::default()).contains(&format!("\n{}: paper behind a label at ", label - 1)));
        // Half as far as the one end that moves.
        let m = changed(&o, &format!("move {b} by 0,200"));
        let by = frame(&m, label).center() - frame(&o, label).center();
        assert!(by.x.abs() < 1.0 && (by.y - 100.0).abs() < 8.0, "{by:?}");
        assert!((frame(&m, label - 1).center() - frame(&m, label).center()).length() < 1.0);
        let m = changed(&o, "move 1 by 0,50");
        assert!((frame(&m, label).center() - frame(&o, label).center() - Vec2::new(0.0, 50.0)).length() < 0.1);
        // Longer words have paper behind them, in the colour of the paper.
        let m = changed(&o, &format!("{label}: \"yes, but only on a Monday\" color red\npaper black"));
        let behind = m.drawing.items.iter().find(|i| draw::is_behind(i)).unwrap();
        let text = m.drawing.items.iter().find(|i| row(i).contains("Monday")).unwrap();
        assert!(behind.frame().contains_rect(text.frame()) && behind.color == m.drawing.paper.color && text.color != behind.color, "{:?}", rows(&m));
        assert_eq!(changed(&o, "remove 1").drawing.items.len(), o.drawing.items.len() - 3);
    }

    #[test]
    fn new_things_go_to_what_is_there() {
        let o = chart();
        let n = changed(&o, "new: round \"Next\"\n4 -> new \"then\"\npaper white grid\ntitle \"Steps\"");
        let said = rows(&n);
        let last = said.iter().position(|r| r.starts_with("round ")).unwrap();
        assert!(frame(&n, last + 1).top() > frame(&n, 6).bottom(), "below all that was there: {said:?}");
        assert_eq!(n.drawing.paper.pattern.id(), "grid");
        assert!(n.drawing.size.y > o.drawing.size.y && n.drawing.canvas().contains_rect(frame(&n, last + 1)));
        assert!(n.drawing.items.iter().any(|i| matches!(&i.shape, Shape::Line { from, .. } if at_edge(Form::Rect, frame(&n, 4), *from).is_some())), "{said:?}");
        // Past the left edge, everything makes room.
        let n = changed(&o, "b2: at -200,60");
        assert!(frame(&n, 2).left() > frame(&o, 2).left() + 200.0 && n.drawing.canvas().contains_rect(frame(&n, 7)));
    }

    #[test]
    fn what_cannot_be_done_is_said_with_its_line() {
        let o = chart();
        for (text, why) in [
            ("remove 9", "there is no 9"),
            ("remove 2\nmove 3 by 1,1", "Line 2: 3 was removed already"),
            ("remove", "say which"),
            ("remove 3 all", "isn't known"),
            ("move 3 down", "by 20,-10"),
            ("1: \"x\"", "only a shape and text"),
            ("3: fill red", "only a shape has"),
            ("3: size 20x20", "is its font"),
            ("2:", "say what to change"),
            ("2: what", "Line 1:"),
            ("a -> 9", "there is no 9"),
            ("move 3 by 5000,0", "at most 2400"),
            ("remove 1-6", "Nothing would be left"),
        ] {
            let said = refused(&o, text);
            assert!(said.contains(why) && said.contains("Nothing was changed"), "{text}: {said}");
        }
    }

    #[test]
    fn a_note_shows_the_new_one_where_the_old_one_was() {
        let text = "![Plan|left|300](Lab.assets/a%20b.png)\n| x |\n| --- |\n| ![p\\|200](<Lab.assets/a b.png>) |\n![o](Lab.assets/o.png) `![c](Lab.assets/a%20b.png)`";
        let new = relink(text, "Lab.md", "Lab.assets/a b.png", "<Lab.assets/a b 2.png>", None, 1.5).unwrap();
        assert_eq!(new, "![Plan|left|450](<Lab.assets/a b 2.png>)\n| x |\n| --- |\n| ![p\\|300](<Lab.assets/a b 2.png>) |\n![o](Lab.assets/o.png) `![c](Lab.assets/a%20b.png)`");
        assert!(relink(text, "Lab.md", "a b.png", "x.png", None, 1.0).unwrap_err().contains("doesn't show"));
        assert!(relink(text, "Lab.md", "Lab.assets/o.png", "x.png", Some("New"), 1.0).unwrap().contains("![New](x.png)"));
    }
}
