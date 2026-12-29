//! Vim mode in formatted editing: the note as the engine sees it.
//!
//! A line is what the reader sees as one: a paragraph, a list item, a line of
//! code, a table cell, a picture or divider (one character). Commands on
//! characters go through the same edits as typing here, so styles and links
//! stay whole. Commands on whole lines work on the note's Markdown lines, as
//! in source editing, and keep what holds a block together: a code block's
//! fences and a table's header row.

use std::cell::OnceCell;

use egui::epaint::text::cursor::LayoutCursor;

use super::*;
use crate::notes::{
    editor::{
        vim::{on_row, Look as Goes, Scratch, Source, VimMode, COLUMN},
        with_formatting,
    },
    format::Format,
    markdown::classify,
    store::MAX_EDIT_BYTES,
    vim::{Goal, Pos, Scroll as By, Span as Part, Surface, Typed},
};

/// The one character a picture or divider counts as.
const OBJECT: &str = "\u{fffc}";

/// What one of the engine's lines is.
#[derive(Clone, Debug)]
enum Ln {
    /// A paragraph, heading or item: its block.
    Text(usize),
    Cell(FieldKey),
    /// A line of a block shown as its source: its bytes in the note, and how
    /// many of the field's characters come before it.
    Code { block: usize, src: Range<usize>, from: usize },
    /// A picture or divider.
    Whole(usize),
}

struct Lines {
    all: Vec<Ln>,
    /// The first line of every block.
    first: Vec<usize>,
}

impl Lines {
    fn of(doc: &Doc) -> Self {
        let mut lines = Lines { all: Vec::with_capacity(doc.blocks.len()), first: Vec::with_capacity(doc.blocks.len()) };
        for (block, blk) in doc.blocks.iter().enumerate() {
            lines.first.push(lines.all.len());
            match &blk.kind {
                Kind::Text(_) => lines.all.push(Ln::Text(block)),
                Kind::Rule | Kind::Image | Kind::Equation(_) => lines.all.push(Ln::Whole(block)),
                Kind::Table(t) => {
                    let cells = (0..t.rows.len()).flat_map(|row| (0..t.cols).map(move |col| Ln::Cell(FieldKey { block, row, col })));
                    lines.all.extend(cells);
                }
                Kind::Code(_) | Kind::Raw => {
                    let body = doc.field_range(FieldKey::body(block)).unwrap_or_default();
                    let (mut at, mut from) = (body.start, 0);
                    for raw in doc.src[body].split('\n') {
                        let len = raw.strip_suffix('\r').unwrap_or(raw).len();
                        lines.all.push(Ln::Code { block, src: at..at + len, from });
                        at += raw.len() + 1;
                        from += raw.chars().count() + 1;
                    }
                }
            }
        }
        lines
    }

    fn last(&self) -> usize {
        self.all.len() - 1
    }

    /// The lines of a block.
    fn of_block(&self, block: usize) -> Range<usize> {
        self.first[block]..self.first.get(block + 1).copied().unwrap_or(self.all.len())
    }

    fn block(&self, line: usize) -> usize {
        match &self.all[line] {
            Ln::Text(block) | Ln::Whole(block) | Ln::Code { block, .. } => *block,
            Ln::Cell(key) => key.block,
        }
    }
}

/// The note while the engine works on it.
struct Page<'a, 'c> {
    f: &'a mut Formatted,
    cx: &'a mut Cx<'c>,
    lines: OnceCell<Lines>,
    look: Goes,
    save: bool,
}

impl Page<'_, '_> {
    fn lines(&self) -> &Lines {
        self.lines.get_or_init(|| Lines::of(&self.f.doc))
    }

    fn ln(&self, line: usize) -> Ln {
        self.lines().all[line].clone()
    }

    fn len(&self, line: usize) -> usize {
        self.line(line).chars().count()
    }

    fn spot(&self, at: Pos) -> Spot {
        match &self.lines().all[at.line] {
            Ln::Text(block) => Spot::new(FieldKey::body(*block), at.col),
            Ln::Cell(key) => Spot::new(*key, at.col),
            Ln::Code { block, from, .. } => Spot::new(FieldKey::body(*block), from + at.col),
            Ln::Whole(block) => Spot::new(FieldKey::body(*block), 0),
        }
    }

    fn pos(&self, spot: Spot) -> Pos {
        let lines = self.lines();
        let block = spot.key.block.min(lines.first.len() - 1);
        let own = lines.of_block(block);
        match &lines.all[own.start] {
            Ln::Text(_) => Pos::new(own.start, spot.at),
            Ln::Whole(_) => Pos::new(own.start, 0),
            Ln::Cell(_) => {
                let cols = self.f.doc.table(block).map_or(1, |t| t.cols);
                Pos::new((own.start + spot.key.row * cols + spot.key.col).min(own.end - 1), spot.at)
            }
            Ln::Code { .. } => {
                let before = lines.all[own.clone()].partition_point(|l| matches!(l, Ln::Code { from, .. } if *from <= spot.at));
                let line = own.start + before.saturating_sub(1);
                let Ln::Code { from, .. } = &lines.all[line] else { return Pos::new(line, 0) };
                Pos::new(line, (spot.at - from).min(self.len(line)))
            }
        }
    }

    /// Put the caret at `at`.
    fn place(&mut self, at: Pos) {
        let spot = self.spot(at);
        let sel = self.f.spanned(spot, spot);
        if sel != self.f.sel {
            self.f.set_sel(sel);
        }
    }

    /// Where the caret is.
    fn caret(&self) -> Pos {
        self.pos(self.f.sel.head())
    }

    /// Replace the note's text. Returns where `caret` is in it.
    fn write(&mut self, text: String, caret: Caret) -> Pos {
        self.f.apply(self.cx, text, caret, EditKind::Other);
        self.lines.take();
        self.caret()
    }

    fn change(&mut self, change: rich::Change) -> Pos {
        self.write(change.text, change.caret)
    }

    /// Work on the note's Markdown as source editing does.
    fn on_source<R>(&self, text: &mut String, op: impl FnOnce(&mut Source) -> R) -> R {
        let mut scratch = Scratch::default();
        op(&mut Source::over(text, Format::Markdown, self.cx.settings, &self.cx.ctx, &mut scratch))
    }

    /// The byte a line's own Markdown line has in it.
    fn byte_in(&self, line: usize) -> usize {
        let doc = &self.f.doc;
        match &self.lines().all[line] {
            Ln::Text(block) | Ln::Whole(block) => doc.blocks[*block].range.start,
            Ln::Cell(key) => doc.table(key.block).map_or(0, |t| t.rows[key.row].line.start),
            Ln::Code { src, .. } => src.start,
        }
    }

    /// A code block with no line in it yet.
    fn hollow(&self, line: usize) -> bool {
        match self.lines().all[line] {
            Ln::Code { block, .. } => matches!(&self.f.doc.blocks[block].kind, Kind::Code(c) if !c.has_lines),
            _ => false,
        }
    }

    /// The Markdown lines of lines `a..=b`, as bytes without the last break.
    /// `alone`: only what the lines themselves are, for changing them in
    /// place. Otherwise a block reached from outside goes whole.
    fn source_lines(&self, a: usize, b: usize, alone: bool) -> Vec<Range<usize>> {
        let (doc, lines) = (&self.f.doc, self.lines());
        let mut out: Vec<Range<usize>> = Vec::new();
        for block in lines.block(a)..=lines.block(b) {
            let own = lines.of_block(block);
            let (lo, hi) = (a.max(own.start), b.min(own.end - 1));
            let outside = a < own.start || b >= own.end;
            let whole = lo == own.start && hi == own.end - 1;
            let blk = &doc.blocks[block];
            let range = match &blk.kind {
                Kind::Text(_) | Kind::Rule | Kind::Image | Kind::Equation(_) => blk.range.clone(),
                Kind::Table(_) if alone => continue,
                Kind::Table(t) => {
                    let (first, last) = ((lo - own.start) / t.cols, (hi - own.start) / t.cols);
                    if first == 0 && (outside || last + 1 == t.rows.len()) {
                        blk.range.clone()
                    } else if last == 0 {
                        // The header stays while there are rows under it.
                        continue;
                    } else {
                        t.rows[first.max(1)].line.start..t.rows[last].line.end
                    }
                }
                _ if whole && outside && !alone => blk.range.clone(),
                _ if self.hollow(lo) => continue,
                _ => match (&lines.all[lo], &lines.all[hi]) {
                    (Ln::Code { src: first, .. }, Ln::Code { src: last, .. }) => first.start..last.end,
                    _ => continue,
                },
            };
            match out.last_mut() {
                Some(last) if matches!(&doc.src[last.end..range.start], "\n" | "\r\n") => last.end = range.end,
                _ => out.push(range),
            }
        }
        out
    }

    /// An end before a line that can't join the one above it doesn't reach
    /// into it.
    fn ends(&self, a: Pos, b: Pos) -> (Pos, Pos) {
        if b.line > a.line && b.col == 0 && !matches!(self.lines().all[b.line], Ln::Text(_)) {
            return (a, Pos::new(b.line - 1, self.len(b.line - 1)));
        }
        (a, b)
    }

    /// The selection that covers a part of the text.
    fn covering(&self, part: Part) -> Sel {
        let (from, to) = match part {
            Part::Chars(a, b) => {
                let (a, b) = self.ends(a, b);
                (self.spot(a), self.spot(b))
            }
            Part::Lines(a, b) => (self.spot(Pos::new(a, 0)), self.spot(Pos::new(b, self.len(b)))),
        };
        self.f.spanned(from, to)
    }

    // ---- On the screen

    /// The layout a line is in, the place of `col` in it, and the line's rows.
    fn rows(&self, at: Pos) -> Option<(Cow<'_, FieldGeo>, LayoutCursor, Range<usize>)> {
        if self.stale() {
            return None;
        }
        let (start, end) = (self.spot(Pos::new(at.line, 0)), self.spot(Pos::new(at.line, self.len(at.line))));
        let field = self.f.field_geo(start.key)?;
        let place = |at: usize| field.galley.layout_from_cursor(CCursor { index: egui::text::CharIndex(at), prefer_next_row: true });
        let (first, last, here) = (place(start.at).row, place(end.at).row, place(start.at + at.col));
        Some((field, here, first..last + 1))
    }

    /// The place at `x` on a row of a field.
    fn on_row(&self, field: &FieldGeo, row: usize, x: f32) -> Pos {
        self.pos(Spot::new(field.key, on_row(&field.galley, row, x - field.left())))
    }

    /// The top and bottom of the row a place is on, below the page's top.
    fn row_at(&self, at: Pos) -> Option<Rangef> {
        let top = self.f.geo.get(self.lines().block(at.line))?.top;
        match self.rows(at) {
            Some((field, place, _)) => {
                let row = field.galley.rows.get(place.row)?;
                let top = top + field.text.y;
                Some(Rangef::new(top + row.min_y(), top + row.max_y()))
            }
            None => self.f.spot_rect(self.spot(at), 1.0).map(|r| r.y_range()),
        }
    }

    /// The first and last line wholly in view once it has moved by `by`.
    fn shown(&self, by: f32) -> Option<(usize, usize)> {
        let view = self.f.view.filter(|_| !self.stale())?.translate(vec2(0.0, by));
        let near = |y: f32| self.pos(self.f.spot_at(vec2(0.0, y))).line;
        let (mut first, mut last) = (near(view.top()), near(view.bottom() - 1.0));
        while first < last && self.row_at(Pos::new(first, 0)).is_some_and(|r| r.min < view.top() - 0.5) {
            first += 1;
        }
        while last > first && self.row_at(Pos::new(last, self.len(last))).is_some_and(|r| r.max > view.bottom() + 0.5) {
            last -= 1;
        }
        Some((first, last))
    }

    // ---- Typing

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        let event = Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
        if self.f.handle(&event, self.cx) {
            return;
        }
        // One the text field does by itself.
        if !matches!(self.f.sel.focus, Focus::Field(_)) {
            return;
        }
        let sel = self.f.sel.range.clone();
        let text = &self.f.content.text;
        let byte = rich::byte_of(text, sel.end);
        let graphemes = |s| unicode_segmentation::UnicodeSegmentation::graphemes(s, true);
        let range = match key {
            Key::Tab => return self.type_text("\t"),
            _ if !sel.is_empty() => sel,
            Key::Backspace => sel.start - graphemes(&text[..byte]).next_back().map_or(0, |c| c.chars().count())..sel.start,
            Key::Delete => sel.start..sel.start + graphemes(&text[byte..]).next().map_or(0, |c| c.chars().count()),
            _ => return,
        };
        if !range.is_empty() {
            self.write_over(range, "");
        }
    }

    fn type_text(&mut self, text: &str) {
        if !matches!(self.f.sel.focus, Focus::Field(_)) {
            self.f.handle(&Event::Text(text.to_owned()), self.cx);
        } else if !text.is_empty() {
            self.write_over(self.f.sel.range.clone(), text);
        }
    }

    /// Put `text` in place of characters `over` of the caret's field, as the
    /// text field does.
    fn write_over(&mut self, over: Range<usize>, text: &str) {
        let f = &mut *self.f;
        let bytes = rich::byte_of(&f.content.text, over.start)..rich::byte_of(&f.content.text, over.end);
        f.buf.clone_from(&f.content.text);
        f.buf.replace_range(bytes, text);
        let end = over.start + text.chars().count();
        let before = std::mem::replace(&mut f.sel.range, end..end);
        f.sel.back = false;
        f.commit(self.cx, before);
    }

    fn step(&mut self, redo: bool) -> Option<Pos> {
        let history = &self.f.history;
        if !(if redo { history.can_redo() } else { history.can_undo() }) {
            return None;
        }
        let at = self.f.step_vim(self.cx, redo);
        self.lines.take();
        Some(self.pos(at))
    }
}

/// `with` on every line of `text`, whose line breaks stay.
fn by_lines(text: &str, with: &dyn Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let content = line.strip_suffix('\r').unwrap_or(line);
        out.push_str(&with(content));
        out.push_str(&line[content.len()..]);
    }
    out
}

/// Where Markdown line `line` starts.
fn line_start(text: &str, line: usize) -> usize {
    text.split_inclusive('\n').take(line).map(str::len).sum()
}

/// The number of the item that `text` starts with, if it is a numbered one.
fn number(text: &str) -> Option<usize> {
    let line = text.lines().next()?;
    (classify(line).kind.list() == Some(List::Number)).then(|| rich::list_number(line))?
}

/// Number the numbered items around Markdown line `line` again, after lines
/// came or went there. `number`: what the item now on it takes when no item
/// comes before it.
fn numbered(text: String, line: usize, number: Option<usize>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let item = |l: usize| lines.get(l).map(|l| classify(l)).filter(|b| b.kind.list().is_some());
    let Some(here) = item(line).filter(|b| b.kind.list() == Some(List::Number)) else { return text };
    let before = (0..line).rev().map_while(|l| item(l).map(|b| (l, b))).find(|(_, b)| b.indent <= here.indent);
    if let Some((above, _)) = before.filter(|(_, b)| b.indent == here.indent && b.kind.list() == Some(List::Number)) {
        return rich::renumber(&text, above);
    }
    let Some(number) = number else { return rich::renumber(&text, line) };
    let at = line_start(&text, line);
    let first = rich::with_number(lines[line], Some(number));
    rich::renumber(&format!("{}{first}{}", &text[..at], &text[at + lines[line].len()..]), line)
}

impl Surface for Page<'_, '_> {
    fn lines(&self) -> usize {
        Page::lines(self).all.len()
    }

    fn line(&self, line: usize) -> Cow<'_, str> {
        match &Page::lines(self).all[line] {
            Ln::Text(block) => Cow::Owned(self.f.doc.rich(FieldKey::body(*block)).content.text),
            Ln::Cell(key) => Cow::Owned(self.f.doc.rich(*key).content.text),
            Ln::Code { src, .. } => Cow::Borrowed(&self.f.doc.src[src.clone()]),
            Ln::Whole(_) => Cow::Borrowed(OBJECT),
        }
    }

    fn blank(&self, line: usize) -> bool {
        match &Page::lines(self).all[line] {
            Ln::Text(block) => self.f.doc.line(*block).is_some_and(|p| p.style == LineStyle::default() && p.content.is_empty()),
            Ln::Code { src, .. } => self.f.doc.src[src.clone()].trim().is_empty(),
            Ln::Cell(_) | Ln::Whole(_) => false,
        }
    }

    fn stale(&self) -> bool {
        self.f.laid != self.f.version
    }

    fn goal(&self, at: Pos) -> Goal {
        match self.rows(at) {
            Some((field, place, rows)) => {
                Goal { row: place.row - rows.start, x: field.left() + field.galley.pos_from_layout_cursor(&place).left() }
            }
            None => Goal { row: 0, x: at.col as f32 * COLUMN },
        }
    }

    fn col_at(&self, line: usize, goal: Goal) -> usize {
        if goal == Goal::END {
            return self.len(line);
        }
        match self.rows(Pos::new(line, 0)) {
            Some((field, _, rows)) => self.on_row(&field, rows.start.saturating_add(goal.row).min(rows.end - 1), goal.x).col,
            None => ((goal.x / COLUMN).round() as usize).min(self.len(line)),
        }
    }

    fn next_line(&self, line: usize, goal: Goal, down: bool) -> Option<usize> {
        let lines = Page::lines(self);
        let own = lines.of_block(lines.block(line));
        let next = match &lines.all[line] {
            Ln::Cell(key) => {
                let cols = self.f.doc.table(key.block)?.cols;
                let beside = if down { line + cols } else { line.wrapping_sub(cols) };
                if own.contains(&beside) {
                    return Some(beside);
                }
                if down { own.end } else { own.start.checked_sub(1)? }
            }
            _ if down => line + 1,
            _ => line.checked_sub(1)?,
        };
        if next > lines.last() {
            return None;
        }
        // Into a table: the cell at the same place.
        let Ln::Cell(key) = &lines.all[next] else { return Some(next) };
        let t = self.f.doc.table(key.block)?;
        let row = if down { 0 } else { t.rows.len() - 1 };
        let col = match self.f.geo.get(key.block).map(|g| &g.deco) {
            Some(Deco::Table { cols, .. }) if !self.stale() => cols.get(1..).unwrap_or_default().partition_point(|&right| right <= goal.x),
            _ => 0,
        };
        Some(lines.first[key.block] + row * t.cols + col.min(t.cols - 1))
    }

    fn next_row(&self, at: Pos, goal: Goal, down: bool) -> Option<Pos> {
        if let Some((field, place, _)) = self.rows(at) {
            let row = if down { Some(place.row + 1).filter(|&r| r < field.galley.rows.len()) } else { place.row.checked_sub(1) };
            if let Some(row) = row {
                return Some(self.on_row(&field, row, goal.x));
            }
        }
        let line = self.next_line(at.line, goal, down)?;
        let row = if down { 0 } else { usize::MAX };
        Some(Pos::new(line, self.col_at(line, Goal { row, x: goal.x })))
    }

    fn row(&self, at: Pos) -> (usize, usize) {
        let len = self.len(at.line);
        let Some((field, place, _)) = self.rows(at) else { return (0, len) };
        let start = self.on_row(&field, place.row, f32::NEG_INFINITY).col;
        (start, (start + field.galley.rows[place.row].char_count_excluding_newline().0).min(len))
    }

    fn in_view(&self) -> (usize, usize) {
        self.shown(0.0).unwrap_or((0, Page::lines(self).last()))
    }

    fn pages(&self, at: Pos, goal: Goal, pages: f32) -> Pos {
        let (Some(view), Some(row)) = (self.f.view, self.row_at(at)) else { return at };
        let x = if goal.x.is_finite() { goal.x } else { f32::MAX };
        let to = self.pos(self.f.spot_at(vec2(x, (row.center() + pages * view.height()).max(0.0))));
        match self.rows(to) {
            // `x` is that of code before it is scrolled sideways.
            Some((field, place, _)) if field.view.is_some() => self.on_row(&field, place.row, x),
            _ => to,
        }
    }

    fn scroll(&mut self, by: By, at: Pos) -> Option<Pos> {
        let to = |align| Goes { by: 0.0, to: Some(Some(align)) };
        match by {
            By::Top => self.look = to(Align::TOP),
            By::Middle => self.look = to(Align::Center),
            By::Bottom => self.look = to(Align::BOTTOM),
            By::Pages(pages) => self.look = Goes { by: pages * self.f.view?.height(), to: None },
            By::Rows(rows) => {
                let view = self.f.view?;
                // As far as there is text to show.
                let (start, end) = (-(view.top() + PAGE_TOP).max(0.0), (self.f.total - view.bottom()).max(0.0));
                let by = (rows * self.row_at(at)?.span()).clamp(start, end);
                let (first, last) = self.shown(by)?;
                let line = at.line.clamp(first, last);
                let moved = (line != at.line).then(|| Pos::new(line, self.col_at(line, self.goal(at))));
                self.look = Goes { by, to: None };
                return moved;
            }
        }
        None
    }

    /// Whole rows of a table, and a selection that leaves it has all of it, as
    /// it shows.
    fn selected(&self, first: usize, last: usize) -> (usize, usize) {
        let table = |line| match self.ln(line) {
            Ln::Cell(key) => {
                let start = line - key.col;
                let cols = self.f.doc.table(key.block).map_or(1, |t| t.cols);
                Some((self.lines().of_block(key.block), start..start + cols))
            }
            _ => None,
        };
        let from = table(first).map_or(first, |(t, row)| if t.end <= last { t.start } else { row.start });
        let to = table(last).map_or(last, |(t, row)| if t.start > first { t.end - 1 } else { row.end - 1 });
        (from, to)
    }

    fn copy(&self, part: Part) -> String {
        let doc = &self.f.doc;
        let text = match part {
            Part::Lines(a, b) => {
                let lines: Vec<&str> = self.source_lines(a, b, false).into_iter().map(|r| &doc.src[r]).collect();
                lines.join("\n")
            }
            Part::Chars(..) => {
                let sel = self.covering(part);
                match sel.focus {
                    Focus::Field(key) => {
                        if doc.field_kind(key) == Some(FieldKind::Literal) {
                            doc.rich(key).content.slice(sel.range).text
                        } else {
                            rich::copy_markdown(doc, key, sel.range)
                        }
                    }
                    Focus::Block(block) => doc.src[doc.blocks[block].range.clone()].to_owned(),
                    Focus::Span(span) => rich::copy_span(doc, &span),
                }
            }
        };
        lines::with_newlines(&text, "\n").into_owned()
    }

    fn delete(&mut self, part: Part) -> Pos {
        let (a, b) = match part {
            Part::Lines(a, b) => (a, b),
            Part::Chars(at, _) => {
                let sel = self.covering(part);
                if matches!(sel.focus, Focus::Field(_)) && sel.range.is_empty() {
                    return at;
                }
                let first = self.f.doc.rich(sel.anchor().min(sel.head()).key).content.attr.get(sel.range.start).map(|attr| attr.marks);
                let one = matches!(sel.focus, Focus::Field(_));
                self.f.set_sel(sel);
                self.f.delete_selection(self.cx);
                // What replaces it looks the same.
                let marks = first.filter(|_| one);
                let from = self.f.sel.range.start;
                self.f.pending = marks.filter(|&m| m != self.f.content.inherit(from).marks).map(|marks| Next::new(marks, from, false));
                self.lines.take();
                return self.caret();
            }
        };
        let gone = self.source_lines(a, b, false);
        let Some(start) = gone.first().map(|r| r.start) else { return Pos::new(a, 0) };
        let col = match self.ln(a) {
            Ln::Cell(key) => key.col,
            _ => 0,
        };
        let line = self.f.doc.line_index(start);
        let number = number(&self.f.doc.src[gone[0].clone()]);
        let mut text = self.f.doc.src.clone();
        self.on_source(&mut text, |s| {
            for range in gone.into_iter().rev() {
                let (first, last) = (s.pos_of_byte(range.start).line, s.pos_of_byte(range.end).line);
                s.delete(Part::Lines(first, last));
            }
        });
        let text = numbered(text, line, number);
        let start = start.min(text.len());
        let at = self.write(text, Caret::Source(start));
        match self.ln(at.line) {
            Ln::Cell(key) => Pos::new(at.line - key.col + col, 0),
            _ => Pos::new(at.line, 0),
        }
    }

    fn part(&mut self, part: Part) -> Pos {
        let count = Surface::lines(self);
        let at = self.delete(part);
        if Surface::lines(self) > count {
            // Pictures left alone are on a line of their own already, above
            // or below the caret's.
            let above = matches!(part, Part::Chars(from, _) if from.line < at.line);
            return if above { at } else { Pos::new(at.line + 1, 0) };
        }
        self.type_in(at, &[Typed::Enter])
    }

    fn clear(&mut self, first: usize, last: usize) -> Pos {
        // What the first one is stays; the others go.
        let rest = match self.ln(first) {
            Ln::Cell(key) => first - key.col + self.f.doc.table(key.block).map_or(1, |t| t.cols),
            _ => first + 1,
        };
        if last >= rest {
            self.delete(Part::Lines(rest, last));
        }
        match self.ln(first) {
            Ln::Text(_) => self.delete(Part::Chars(Pos::new(first, 0), Pos::new(first, self.len(first)))),
            Ln::Cell(_) => {
                for line in first..=last.min(rest - 1) {
                    self.delete(Part::Chars(Pos::new(line, 0), Pos::new(line, self.len(line))));
                }
                Pos::new(first, 0)
            }
            Ln::Code { .. } if self.hollow(first) => Pos::new(first, 0),
            Ln::Code { src, .. } => {
                let mut text = self.f.doc.src.clone();
                let byte = self.on_source(&mut text, |s| {
                    let line = s.pos_of_byte(src.start).line;
                    let at = s.clear(line, line);
                    s.byte(at)
                });
                self.write(text, Caret::Source(byte))
            }
            Ln::Whole(block) => {
                let mut text = self.f.doc.src.clone();
                text.replace_range(self.f.doc.blocks[block].range.clone(), "");
                self.write(text, Caret::Field(FieldKey::body(block), 0))
            }
        }
    }

    fn put(&mut self, at: Pos, text: &str) -> Pos {
        if let Ln::Whole(_) = self.ln(at.line) {
            let (_, last) = self.put_lines(at.line, at.col > 0, text);
            return Pos::new(last, self.len(last));
        }
        let spot = self.spot(at);
        let change = rich::paste(&self.f.doc, spot.key, spot.at..spot.at, text);
        self.change(change)
    }

    fn put_lines(&mut self, line: usize, below: bool, text: &str) -> (usize, usize) {
        let doc = &self.f.doc;
        let nl = doc.newline;
        let text = lines::with_newlines(text, nl);
        let (at, below) = match self.ln(line) {
            Ln::Code { block, src, .. } => {
                // Written as code, whatever it is.
                let body = doc.field_range(FieldKey::body(block)).unwrap_or_default();
                let new = if self.hollow(line) {
                    text.clone().into_owned()
                } else if below {
                    format!("{}{nl}{text}{}", &doc.src[body.start..src.end], &doc.src[src.end..body.end])
                } else {
                    format!("{}{text}{nl}{}", &doc.src[body.start..src.start], &doc.src[src.start..body.end])
                };
                let new = doc.replace_field(FieldKey::body(block), &new);
                let first = line + usize::from(below && !self.hollow(line));
                self.write(new, Caret::Block(block));
                let last = first + text.matches('\n').count();
                return (first.min(Page::lines(self).last()), last.min(Page::lines(self).last()));
            }
            Ln::Cell(key) => {
                let range = doc.blocks[key.block].range.clone();
                let rows = text.lines().all(|l| l.trim_start().starts_with('|'));
                match doc.table(key.block) {
                    // Rows go among the rows, under the header.
                    Some(t) if rows => match t.rows.get((key.row + usize::from(below)).max(1)) {
                        Some(row) => (row.line.start, false),
                        None => (range.end, true),
                    },
                    // Anything else would end the table in the middle.
                    _ => (if below { range.end } else { range.start }, below),
                }
            }
            Ln::Text(block) | Ln::Whole(block) => {
                let range = doc.blocks[block].range.clone();
                (if below { range.end } else { range.start }, below)
            }
        };
        let (before, after) = (&doc.src[..at], &doc.src[at..]);
        let new = if below { format!("{before}{nl}{text}{after}") } else { format!("{before}{text}{nl}{after}") };
        let first = doc.line_index(at) + usize::from(below);
        let last = first + text.matches('\n').count();
        let new = numbered(new, first, number(&text));
        let (from, to) = (line_start(&new, first), line_start(&new, last));
        let first = self.write(new, Caret::Source(from)).line;
        let to = self.f.resolve(Caret::Source(to)).head();
        (first, self.pos(to).line.max(first))
    }

    fn open(&mut self, line: usize, below: bool) -> Pos {
        match self.ln(line) {
            Ln::Cell(key) => {
                let row = rich::table_op(&self.f.doc, key.block, TableOp::InsertRow(key.row + usize::from(below)));
                let Some(change) = row else { return Pos::new(line, 0) };
                let row = (key.row + usize::from(below)).max(1);
                self.write(change.text, Caret::Field(FieldKey { row, ..key }, 0))
            }
            // Its one empty line is there to type in.
            _ if self.hollow(line) => Pos::new(line, 0),
            _ => {
                let mut at = self.byte_in(line);
                if let (Ln::Whole(block), true) = (self.ln(line), below) {
                    // An equation may have several lines: below the last.
                    let range = self.f.doc.blocks[block].range.clone();
                    at += self.f.doc.src[range].trim_end().rfind('\n').map_or(0, |i| i + 1);
                }
                let mut text = self.f.doc.src.clone();
                let byte = self.on_source(&mut text, |s| {
                    let at = s.open(s.pos_of_byte(at).line, below);
                    s.byte(at)
                });
                let line = text[..byte].matches('\n').count();
                self.write(numbered(text, line, None), Caret::Source(byte))
            }
        }
    }

    fn rewrite(&mut self, part: Part, with: &dyn Fn(&str) -> String) {
        let sel = self.covering(part);
        let fields = match sel.focus {
            Focus::Field(key) => vec![(key, sel.range)],
            Focus::Block(_) => return,
            Focus::Span(span) => span.fields(&self.f.doc),
        };
        let text = rich::on_fields(&self.f.doc, &fields, |doc, key, range| {
            let new = by_lines(&doc.rich(key).content.slice(range.clone()).text, with);
            rich::set_text(doc, key, range, &new)
        });
        let keep = self.f.sel.clone();
        self.f.apply_sel(self.cx, text, keep, EditKind::Other);
        self.lines.take();
    }

    fn indent(&mut self, first: usize, last: usize, by: isize) {
        let ranges = self.source_lines(first, last, true);
        if ranges.is_empty() {
            return;
        }
        let mut text = self.f.doc.src.clone();
        self.on_source(&mut text, |s| {
            for range in ranges.into_iter().rev() {
                let (first, last) = (s.pos_of_byte(range.start).line, s.pos_of_byte(range.end).line);
                s.indent(first, last, by);
            }
        });
        let keep = self.f.sel.clone();
        self.f.apply_sel(self.cx, text, keep, EditKind::Other);
        self.lines.take();
    }

    fn join(&mut self, line: usize, times: usize, space: bool) -> Option<Pos> {
        let mut at = None;
        for _ in 0..times {
            if line >= Page::lines(self).last() {
                break;
            }
            match (self.ln(line), self.ln(line + 1)) {
                (Ln::Text(block), Ln::Text(below)) => {
                    let (up, low) = (self.line(line), self.line(line + 1));
                    let apart = space && !up.is_empty() && !up.ends_with([' ', '\t']) && !low.is_empty() && !low.starts_with(')');
                    let source = self.f.doc.line_index(self.f.doc.blocks[below].range.start);
                    let rich::Back::Edit(change) = rich::delete_at_end(&self.f.doc, block) else { break };
                    let to = self.write(numbered(change.text, source, None), change.caret);
                    if apart {
                        let c = rich::edit(&self.f.doc, FieldKey::body(block), to.col..to.col, " ", &Attr::default());
                        self.change(c);
                    }
                    at = Some(to);
                }
                (Ln::Code { block, src, .. }, Ln::Code { block: other, .. }) if block == other => {
                    let mut text = self.f.doc.src.clone();
                    let byte = self.on_source(&mut text, |s| {
                        let to = s.join(s.pos_of_byte(src.start).line, 1, space)?;
                        Some(s.byte(to))
                    });
                    at = Some(self.write(text, Caret::Source(byte?)));
                }
                _ => break,
            }
        }
        at
    }

    fn type_in(&mut self, at: Pos, typed: &[Typed]) -> Pos {
        self.place(at);
        for typed in typed {
            match typed {
                // The table takes care of the bar in a link.
                Typed::Text(text) | Typed::Link(text) => self.type_text(text),
                Typed::Paste(text) => self.f.paste(self.cx, text, self.cx.settings.editor_paste_plain),
                Typed::Enter => self.press(Key::Enter, Modifiers::NONE),
                Typed::Tab => self.press(Key::Tab, Modifiers::NONE),
                Typed::Untab => self.press(Key::Tab, Modifiers::SHIFT),
                Typed::Backspace => self.press(Key::Backspace, Modifiers::NONE),
                Typed::Delete => self.press(Key::Delete, Modifiers::NONE),
            }
        }
        // Nothing to suggest links for.
        self.f.typed = false;
        self.lines.take();
        self.caret()
    }

    fn untype(&mut self, from: Pos, to: Pos) -> Pos {
        let named = self.f.named.filter(|(version, _)| *version == self.f.version);
        let at = self.delete(Part::Chars(from, to));
        let Focus::Field(key) = self.f.sel.focus else { return at };
        let Some((_, since)) = named else { return at };
        // The letter had put marks back, which style the text after all.
        self.f.autostyle(self.cx, key, self.f.sel.range.end.saturating_sub(since));
        self.lines.take();
        self.caret()
    }

    fn group(&mut self, on: bool, at: Pos) {
        if on {
            self.place(at);
        }
        self.f.history.group(on);
    }

    fn undo(&mut self) -> Option<Pos> {
        self.step(false)
    }

    fn redo(&mut self) -> Option<Pos> {
        self.step(true)
    }

    fn save(&mut self) {
        self.save = true;
    }

    fn set_clipboard(&mut self, text: String) {
        // Other programs get plain text as it reads, as Copy gives it.
        let plain = rich::parse_inline(&text).content;
        let literal = matches!(self.f.sel.focus, Focus::Field(key) if self.f.doc.field_kind(key) == Some(FieldKind::Literal));
        let plain = !text.contains('\n') && !plain.styled() && !literal && matches!(self.f.sel.focus, Focus::Field(_));
        let text = if plain { rich::parse_inline(&text).content.text } else { text };
        self.cx.pastes.copied(&text, !plain && !literal);
        self.cx.ctx.copy_text(text);
    }

    fn ask_clipboard(&mut self) {
        self.cx.ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
    }

    fn paste_is_plain(&mut self) -> bool {
        self.cx.pastes.next_is_plain(self.cx.settings.editor_paste_plain)
    }

    fn foreign(&mut self, at: Pos, text: String, plain: bool) -> String {
        let kind = match self.ln(at.line) {
            Ln::Code { .. } => FieldKind::Literal,
            Ln::Cell(_) => FieldKind::Cell,
            Ln::Text(_) | Ln::Whole(_) => FieldKind::Line,
        };
        if !plain {
            return with_formatting(&text, || Some(kind)).unwrap_or(text);
        }
        let text = self.cx.pastes.plain(&text).into_owned();
        if kind == FieldKind::Literal {
            return text;
        }
        // It is written as Markdown that shows it as it is.
        text.split('\n').map(insert::plain_line).collect::<Vec<_>>().join("\n")
    }

    fn room(&self) -> usize {
        (MAX_EDIT_BYTES as usize).saturating_sub(self.f.doc.src.len())
    }
}

/// Take Vim's keys out of this frame's input and carry them out, before
/// anything else sees the rest. Returns whether there were any, and the input
/// that waits for the next frame.
pub(super) fn keys(ui: &egui::Ui, f: &mut Formatted, vim: &mut VimMode, cx: &mut Cx, popup: bool) -> (bool, Vec<Event>) {
    let now = (f.sel.anchor(), f.sel.head());
    let begin = std::mem::take(&mut vim.begin);
    let wants = begin || ui.input(|i| vim.wants(&i.events));
    // A drag is the page's own until the button is up.
    let moved = vim.spots != Some(now) && (wants || !ui.input(|i| i.pointer.any_down()));
    let inserting = vim.keys.inserting();
    let held = if inserting { VimMode::hold_typing(ui, popup, true) } else { Vec::new() };
    if !wants && !moved {
        if inserting {
            vim.note_typed(ui, popup, cx.now);
        }
        return (false, held);
    }
    let kept = f.sel.clone();
    // Select all has the whole note, a heading's marks too.
    let all = matches!(kept.focus, Focus::Span(Span { all: true, .. }));
    let mut s = Page { f, cx, lines: OnceCell::new(), look: Goes::default(), save: false };
    let head = s.pos(now.1);
    if moved {
        if now.0 == now.1 || inserting {
            vim.keys.moved(head, &mut s);
        } else if all {
            vim.keys.selected_all(&s);
        } else if now.0 < now.1 {
            vim.keys.selected(s.pos(now.0), before(&s, head));
        } else {
            vim.keys.selected(before(&s, s.pos(now.0)), head);
        }
        if inserting && s.f.sel != kept {
            s.f.set_sel(kept);
        }
    } else if inserting {
        vim.keys.cursor = head;
    }
    if begin {
        vim.keys.key(crate::notes::vim::Key::Char('i'), &mut s);
    }
    let (handled, mut rest) = vim.feed(ui, &mut s, popup, true);
    rest.extend(held);
    if handled || moved && !inserting && !all {
        let keys = &vim.keys;
        let part = if keys.visual() { keys.selection(&s) } else { Part::Chars(keys.cursor, keys.cursor) };
        let sel = selection(&s, part, keys.visual() && keys.cursor < keys.anchor);
        if sel != s.f.sel {
            let scroll = std::mem::replace(&mut s.f.scroll, Scroll::None);
            s.f.set_sel(sel);
            s.f.scroll = scroll;
        }
        if handled {
            s.f.scroll = Scroll::None;
            vim.look = if s.look == Goes::default() { Goes { by: 0.0, to: Some(None) } } else { s.look };
        }
    }
    if !vim.keys.inserting() {
        s.f.pending = None;
        s.f.lead = None;
    }
    vim.at = Some(s.spot(vim.keys.cursor));
    s.cx.output.save |= s.save;
    vim.spots = Some((f.sel.anchor(), f.sel.head()));
    (handled, rest)
}

/// The character before `at`: the line break above, at a line's start.
fn before(s: &Page, at: Pos) -> Pos {
    if at.col > 0 {
        let line = s.line(at.line);
        let last = rich::byte_of(&line, at.col);
        let cluster = unicode_segmentation::UnicodeSegmentation::graphemes(&line[..last], true).next_back();
        return Pos::new(at.line, at.col - cluster.map_or(1, |c| c.chars().count()));
    }
    match at.line.checked_sub(1) {
        Some(above) => Pos::new(above, s.len(above)),
        None => at,
    }
}

/// What the page shows selected for the engine's selection. `back`: its
/// cursor is at the start.
fn selection(s: &Page, part: Part, back: bool) -> Sel {
    let mut sel = s.covering(part);
    match &mut sel.focus {
        Focus::Span(span) if back => std::mem::swap(&mut span.anchor, &mut span.head),
        Focus::Span(_) | Focus::Block(_) => {}
        Focus::Field(_) => sel.back = back && !sel.range.is_empty(),
    }
    sel
}

impl Formatted {
    /// Undo or redo. Either way the cursor goes where the change began.
    pub(super) fn step_vim(&mut self, cx: &mut Cx, redo: bool) -> Spot {
        let from = self.history.redoes_from().filter(|_| redo);
        self.undo(cx, redo);
        let from = from.unwrap_or_else(|| self.sel.clone());
        let at = from.anchor().min(from.head());
        self.spanned(at, at).head()
    }

    /// Move the view as this frame's keys asked.
    pub(super) fn follow_vim(&mut self, ui: &egui::Ui, vim: &mut VimMode, origin: Pos2, width: f32, code: &code::Look) {
        let look = std::mem::take(&mut vim.look);
        vim.scrolls = look != Goes::default();
        if look.by != 0.0 {
            ui.scroll_with_delta(vec2(0.0, -look.by));
        }
        if let Some(align) = look.to {
            if let Some(rect) = self.spot_rect(vim.at.unwrap_or(self.sel.head()), width) {
                ui.scroll_to_rect(rect.translate(origin.to_vec2()), align);
            }
            self.reveal_in_code(ui.ctx(), code);
        }
    }

    /// Draw the cursor of a selection over several fields, where no text
    /// field is there to do it.
    pub(super) fn paint_cursor(&self, ui: &mut egui::Ui, at: Spot, look: crate::caret::Look, style: &Style) {
        let Some(top) = self.geo.get(at.key.block).map(|g| g.top) else { return };
        let Some(field) = self.field_geo(at.key) else { return };
        let font = format_for(style, field.look, &Attr::default()).font_id;
        let cursor = CCursor { index: egui::text::CharIndex(at.at), prefer_next_row: true };
        let (origin, clip) = (self.origin + vec2(0.0, top), ui.clip_rect());
        if let Some(view) = field.view {
            ui.set_clip_rect(clip.intersect(view.translate(origin.to_vec2())));
        }
        crate::caret::paint(ui, look, &field.galley, origin + field.text, cursor, &font);
        ui.set_clip_rect(clip);
    }

    /// What the frame did, for the next one's keys.
    pub(super) fn leave_vim(&self, ui: &egui::Ui, vim: &mut VimMode, base: Id, focused: bool, composing: bool) {
        if std::mem::take(&mut vim.typed) || composing {
            vim.spots = Some((self.sel.anchor(), self.sel.head()));
        }
        if !focused {
            // What was typed until now is a change of its own.
            vim.spots = vim.spots.filter(|_| !vim.keys.inserting());
            return;
        }
        // Escape is a key like any other: the text keeps the focus.
        let filter = EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|m| m.set_focus_lock_filter(self.focus_id(base), filter));
        if !vim.keys.inserting() {
            // Keys are commands here, never text to compose.
            ui.output_mut(|o| o.ime = None);
        }
    }
}

#[cfg(test)]
mod tests;
