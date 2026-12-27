//! Writes an equation where it is drawn. Its LaTeX stays the only thing there
//! is: a caret is a byte of it that has a [`Shape::Stop`], every key changes
//! the source, and a change that couldn't be read again isn't made.
use std::ops::Range;

use super::parse::{self, Item, Places, Row, Slot};
use super::symbols::FUNCTIONS;
use super::{layout, Class, Equation, Error, Shape, MAX_SOURCE};

/// The most steps that can be undone.
const STEPS: usize = 100;

/// A place for the caret, in sizes of the equation's letters.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stop {
    /// The byte of the source that is here.
    pub at: usize,
    pub x: f32,
    /// Up from the line the equation stands on.
    pub y: f32,
    /// The size of the letters here.
    pub em: f32,
    /// How far its row reaches up and down.
    pub h: f32,
    pub d: f32,
    /// An empty box, as wide as [`Stop::BOX`].
    pub empty: bool,
}

impl Stop {
    /// How wide an empty box is, in its letters' size.
    pub const BOX: f32 = 0.62;
}

/// Read and place an equation as it is edited.
pub(crate) fn equation(source: &str, display: bool, width: &mut dyn FnMut(char) -> f32) -> Result<(Equation, Vec<Stop>), Error> {
    let (nodes, _) = read(source)?;
    let eq = layout::equation(&nodes, display, width)?;
    let stops = stops(&eq);
    Ok((eq, stops))
}

fn read(source: &str) -> Result<(Vec<parse::Node>, Places), Error> {
    if source.len() > MAX_SOURCE {
        return Err(Error { message: "This equation is too long".into(), at: MAX_SOURCE });
    }
    parse::read(source)
}

fn stops(eq: &Equation) -> Vec<Stop> {
    let mut out: Vec<Stop> = eq
        .parts
        .iter()
        .filter_map(|p| match p.shape {
            Shape::Stop { at, em, h, d, empty } => Some(Stop { at, x: p.x, y: p.y, em, h, d, empty }),
            _ => None,
        })
        .collect();
    out.sort_by_key(|s| s.at);
    out.dedup_by_key(|s| s.at);
    out
}

/// `source` with braces around every argument (`x^2` is `x^{2}`), so that there
/// is a place before and after each to type in. It is the same equation.
pub(crate) fn braced(source: &str) -> String {
    let Ok((_, places)) = read(source) else { return source.to_owned() };
    if places.bare.is_empty() {
        return source.to_owned();
    }
    // One argument may end where the next starts.
    let mut marks: Vec<(usize, char)> = places.bare.iter().flat_map(|&(start, end)| [(end, '}'), (start, '{')]).collect();
    marks.sort_by_key(|&(at, c)| (at, c == '{'));
    let mut out = String::with_capacity(source.len() + marks.len());
    let mut done = 0;
    for (at, c) in marks {
        out.push_str(&source[done..at]);
        out.push(c);
        done = at;
    }
    out.push_str(&source[done..]);
    out
}

/// What the source has at its places.
struct Map {
    rows: Vec<Row>,
    grids: Vec<parse::Grid>,
    stops: Vec<Stop>,
}

impl Map {
    fn new(source: &str) -> Option<Self> {
        let (nodes, places) = read(source).ok()?;
        let eq = layout::equation(&nodes, true, &mut |_| 0.6).ok()?;
        Some(Self { rows: places.rows, grids: places.grids, stops: stops(&eq) })
    }

    fn stop(&self, at: usize) -> Option<&Stop> {
        self.stops.binary_search_by_key(&at, |s| s.at).ok().map(|i| &self.stops[i])
    }

    /// The place that is `at`, or else the one closest to it.
    fn nearest(&self, at: usize) -> usize {
        self.stops.iter().map(|s| s.at).min_by_key(|&s| (s.abs_diff(at), s < at)).unwrap_or(0)
    }

    fn next(&self, at: usize) -> Option<usize> {
        self.stops.get(self.stops.partition_point(|s| s.at <= at)).map(|s| s.at)
    }

    fn previous(&self, at: usize) -> Option<usize> {
        self.stops[..self.stops.partition_point(|s| s.at < at)].last().map(|s| s.at)
    }

    /// The row a caret at `at` is in.
    fn row(&self, at: usize) -> Option<usize> {
        let holds = |r: &Row| if r.slot == Slot::Hole { r.start == at } else { r.start <= at && at <= r.end };
        (0..self.rows.len()).filter(|&i| holds(&self.rows[i])).min_by_key(|&i| (self.rows[i].slot != Slot::Hole, self.rows[i].end - self.rows[i].start))
    }

    /// The row and item that row `r` is in.
    fn parent(&self, r: usize) -> Option<(usize, usize)> {
        let Row { start, end, slot, .. } = self.rows[r];
        let holds = |i: &Item| if slot == Slot::Hole { i.start <= start && end <= i.end } else { i.start < start && end < i.end };
        let of = |p: usize| self.rows[p].items.iter().position(holds).map(|i| (p, i));
        (0..self.rows.len()).filter(|&p| p != r && self.rows[p].slot != Slot::Hole).filter_map(of).min_by_key(|&(p, _)| self.rows[p].end - self.rows[p].start)
    }

    /// The places between the items of a row: before `items[i]`, or at the end.
    fn before(&self, r: usize, i: usize) -> usize {
        self.rows[r].items.get(i).map_or(self.rows[r].end, |i| i.start)
    }

    /// How many items of row `r` are before a caret at `at`. One after what an
    /// item's scripts are on is inside that item.
    fn index(&self, r: usize, at: usize) -> usize {
        self.rows[r].items.partition_point(|i| i.start < at)
    }

    /// Nothing is written in row `r`.
    fn blank(&self, r: usize) -> bool {
        match self.rows[r].items.as_slice() {
            [] => true,
            [one] => self.rows.iter().any(|h| h.slot == Slot::Hole && (h.start, h.end) == (one.start, one.end)),
            _ => false,
        }
    }

    /// The rows directly in an item.
    fn inside(&self, r: usize, i: usize) -> Vec<usize> {
        (0..self.rows.len()).filter(|&c| self.parent(c) == Some((r, i))).collect()
    }

    /// The cell around a caret: its row, and its place in the table.
    fn cell(&self, at: usize) -> Option<(usize, (usize, usize, usize))> {
        let mut r = self.row(at)?;
        loop {
            if let Slot::Cell { grid, row, column } = self.rows[r].slot {
                return Some((r, (grid, row, column)));
            }
            let parent = self.parent(r);
            // One divided by an `\over` is around its two parts.
            let around = |c: &Row| c.start <= self.rows[r].start && self.rows[r].end <= c.end;
            for (i, c) in self.rows.iter().enumerate().filter(|(_, c)| around(c)) {
                if let Slot::Cell { grid, row, column } = c.slot {
                    if self.parent(i) == parent {
                        return Some((i, (grid, row, column)));
                    }
                }
            }
            r = parent?.0;
        }
    }

    /// The cells of row `row` of a table, from the left.
    fn cells(&self, grid: usize, row: usize) -> Vec<&Row> {
        let mut out: Vec<&Row> = self.rows.iter().filter(|r| matches!(r.slot, Slot::Cell { grid: g, row: n, .. } if (g, n) == (grid, row))).collect();
        out.sort_by_key(|r| r.start);
        out
    }

    fn height(&self, grid: usize) -> usize {
        let last = |r: &Row| match r.slot {
            Slot::Cell { grid: g, row, .. } if g == grid => Some(row + 1),
            _ => None,
        };
        self.rows.iter().filter_map(last).max().unwrap_or(0)
    }
}

/// What can be done to the table the caret is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    AddRow,
    AddColumn,
    RemoveRow,
    RemoveColumn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Go {
    Left,
    Right,
    Up,
    Down,
    /// The ends of the row it is in.
    Start,
    End,
}

/// The caret in a drawn equation, and what was done with it. The source is the
/// form's own, which may change it too: [`Caret::follow`] before anything else.
#[derive(Default)]
pub(crate) struct Caret {
    at: usize,
    /// Where a selection started.
    anchor: Option<usize>,
    /// What the rest was worked out for.
    source: String,
    map: Option<Map>,
    /// `source` is one the form had, and not only the empty start.
    known: bool,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
}

impl Caret {
    /// Go by `tex`, with braces where they are missing. `false` when it can't
    /// be read, and so not be edited here.
    pub(crate) fn follow(&mut self, tex: &mut String) -> bool {
        if self.map.is_some() && self.source == *tex {
            return true;
        }
        let whole = braced(tex);
        let Some(map) = Map::new(&whole) else {
            self.map = None;
            return false;
        };
        if std::mem::replace(&mut self.known, true) && self.source != whole {
            self.remember();
        }
        self.at = map.nearest(self.at);
        self.anchor = None;
        self.source.clone_from(&whole);
        self.map = Some(map);
        *tex = whole;
        true
    }

    /// The source is about to be another one.
    fn remember(&mut self) {
        self.undo.push((std::mem::take(&mut self.source), self.at));
        if self.undo.len() > STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    pub(crate) fn at(&self) -> usize {
        self.at
    }

    /// What LaTeX typed at the caret takes the place of: the selection, or
    /// nothing, inside the braces of an empty box.
    pub(crate) fn source_range(&self) -> Range<usize> {
        if let Some((source, _)) = self.selection() {
            return source;
        }
        let at = self.at + usize::from(self.map.as_ref().is_some_and(|m| m.row(self.at).is_some_and(|r| m.rows[r].slot == Slot::Hole)));
        at..at
    }

    /// The first and last place of the part the caret is in, unless that is
    /// the whole equation.
    pub(crate) fn part_around(&self) -> Option<Range<usize>> {
        let map = self.map.as_ref()?;
        let r = map.row(self.at).filter(|&r| map.parent(r).is_some())?;
        Some(map.rows[r].start..map.rows[r].end)
    }

    /// Put the caret at the place closest to a byte of the source.
    pub(crate) fn put(&mut self, at: usize, select: bool) {
        let Some(map) = &self.map else { return };
        self.anchor = select.then_some(self.anchor.unwrap_or(self.at));
        self.at = map.nearest(at);
    }

    pub(crate) fn select_all(&mut self) {
        let Some(map) = &self.map else { return };
        self.anchor = map.stops.first().map(|s| s.at);
        self.at = map.stops.last().map_or(0, |s| s.at);
    }

    /// Select all of the row the caret is in.
    pub(crate) fn select_row(&mut self) {
        let Some(row) = self.map.as_ref().and_then(|m| m.row(self.at).map(|r| &m.rows[r])) else { return };
        (self.anchor, self.at) = (Some(row.start), row.end);
        self.settle();
    }

    /// The bytes selected, always whole items of one row, and the places at its
    /// ends.
    pub(crate) fn selected(&self) -> Option<Range<usize>> {
        self.selection().map(|(_, places)| places)
    }

    /// The source selected, and the places at its ends.
    fn selection(&self) -> Option<(Range<usize>, Range<usize>)> {
        let (map, anchor) = (self.map.as_ref()?, self.anchor?);
        if anchor == self.at {
            return None;
        }
        // The rows each end is in, from the innermost, with the items around it.
        let around = |at: usize| {
            let mut out = Vec::new();
            let mut r = map.row(at);
            let first = r.map(|r| {
                let i = map.index(r, at);
                let whole = map.rows[r].items.get(i).is_some_and(|n| n.start == at) || at == map.rows[r].end;
                if whole { (i, i) } else { (i.saturating_sub(1), i) }
            });
            let mut items = first.unwrap_or_default();
            while let Some(row) = r {
                out.push((row, items));
                r = map.parent(row).map(|(p, i)| {
                    items = (i, i + 1);
                    p
                });
            }
            out
        };
        let (a, b) = (around(anchor), around(self.at));
        let common = a.iter().find_map(|(r, a)| b.iter().find(|(s, _)| s == r).map(|(_, b)| (*r, a.0.min(b.0), a.1.max(b.1))));
        let Some((r, from, to)) = common else {
            // Over several lines: everything.
            return Some((0..self.source.len(), map.stops.first()?.at..map.stops.last()?.at));
        };
        let items = map.rows[r].items.get(from..to).filter(|i| !i.is_empty())?;
        Some((items[0].start..items[items.len() - 1].end, map.before(r, from)..map.before(r, to)))
    }

    /// The source of what is selected.
    pub(crate) fn copied(&self) -> Option<&str> {
        self.selection().map(|(source, _)| &self.source[source])
    }

    /// Whether the caret is in a table, and whether that can have more columns.
    pub(crate) fn table(&self) -> Option<bool> {
        let map = self.map.as_ref()?;
        map.cell(self.at).map(|(_, (grid, ..))| map.grids[grid].columns)
    }

    /// Whether the caret is in a power, an index or the like.
    pub(crate) fn in_script(&self) -> bool {
        self.map.as_ref().is_some_and(|m| m.row(self.at).is_some_and(|r| m.rows[r].slot == Slot::Script))
    }

    pub(crate) fn go(&mut self, to: Go, select: bool) {
        let Some(map) = &self.map else { return };
        if !select {
            if let Some(Range { start, end }) = self.selected() {
                self.anchor = None;
                if matches!(to, Go::Left | Go::Right) {
                    self.at = if to == Go::Left { start } else { end };
                    return;
                }
            }
        }
        let row = map.row(self.at);
        let out = |after: bool| row.and_then(|r| map.parent(r)).map(|(p, i)| map.before(p, i + usize::from(after)));
        let at = match to {
            // A selection takes whole items, and then what they are in.
            Go::Left if select => row.and_then(|r| map.index(r, self.at).checked_sub(1).map(|i| map.before(r, i))).or_else(|| out(false)).or_else(|| map.previous(self.at)),
            Go::Right if select => row
                .and_then(|r| {
                    let i = map.rows[r].items.partition_point(|i| i.start <= self.at);
                    (self.at < map.rows[r].end).then(|| map.before(r, i))
                })
                .or_else(|| out(true))
                .or_else(|| map.next(self.at)),
            Go::Left => map.previous(self.at),
            Go::Right => map.next(self.at),
            Go::Start => row.map(|r| map.rows[r].start),
            Go::End => row.map(|r| if map.rows[r].slot == Slot::Hole { map.rows[r].start } else { map.rows[r].end }),
            Go::Up | Go::Down => {
                let sign = if to == Go::Up { 1.0 } else { -1.0 };
                let middle = |s: &Stop| s.y + 0.25 * s.em;
                map.stop(self.at).and_then(|here| {
                    let far = |s: &Stop| (s.x - here.x).abs() * 4.0 + (middle(s) - middle(here)).abs();
                    let within = |range: Range<usize>| {
                        let there = map.stops.iter().filter(|s| range.contains(&s.at) && (middle(s) - middle(here)) * sign > 0.2 * here.em.min(s.em));
                        there.min_by(|a, b| far(a).total_cmp(&far(b))).map(|s| s.at)
                    };
                    // From one part of a fraction to the other, before out of it.
                    let mut r = row;
                    while let Some((p, i)) = r.and_then(|r| map.parent(r)) {
                        let item = map.rows[p].items[i];
                        if let Some(at) = within(item.start + 1..item.end) {
                            return Some(at);
                        }
                        r = Some(p);
                    }
                    within(0..usize::MAX)
                })
            }
        };
        let Some(at) = at else { return };
        self.put(at, select);
    }

    /// Tab: the next empty box, or else the next part of what the caret is in,
    /// or else out of it.
    pub(crate) fn tab(&mut self, back: bool) {
        let Some(map) = &self.map else { return };
        let mut empty = map.stops.iter().filter(|s| s.empty).map(|s| s.at);
        let box_ = if back { empty.rfind(|&s| s < self.at) } else { empty.find(|&s| s > self.at) };
        let around = map.row(self.at).and_then(|r| map.parent(r));
        let part = || {
            let (p, i) = around?;
            let mut rows = map.inside(p, i);
            rows.sort_by_key(|&r| map.rows[r].start);
            if back { rows.iter().rev().map(|&r| map.rows[r].end).find(|&s| s < self.at) } else { rows.iter().map(|&r| map.rows[r].start).find(|&s| s > self.at) }
        };
        let out = || around.map(|(p, i)| map.before(p, i + usize::from(!back)));
        let end = || if back { map.stops.first() } else { map.stops.last() }.map(|s| s.at);
        if let Some(at) = box_.or_else(part).or_else(out).or_else(end) {
            self.put(at, false);
        }
    }

    /// Out of the part the caret is in, to its right.
    fn leave(&mut self) -> bool {
        let Some(map) = &self.map else { return false };
        let Some((p, i)) = map.row(self.at).and_then(|r| map.parent(r)) else { return false };
        self.put(map.before(p, i + 1), false);
        true
    }

    /// The caret may only be where there is a place for it.
    fn settle(&mut self) {
        let Some(map) = &self.map else { return };
        self.at = map.nearest(self.at);
        self.anchor = self.anchor.map(|a| map.nearest(a));
    }

    fn step(&mut self, tex: &mut String, back: bool) {
        let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
        let Some((source, at)) = from.pop() else { return };
        let Some(map) = Map::new(&source) else { return };
        to.push((std::mem::replace(&mut self.source, source), self.at));
        (self.at, self.anchor) = (map.nearest(at), None);
        self.map = Some(map);
        tex.clone_from(&self.source);
    }

    pub(crate) fn undo(&mut self, tex: &mut String) {
        self.step(tex, true);
    }

    pub(crate) fn redo(&mut self, tex: &mut String) {
        self.step(tex, false);
    }

    /// Write `new` over `range`, with the caret `caret` bytes into it. Nothing
    /// changes when the equation couldn't be read any more.
    fn write(&mut self, tex: &mut String, range: Range<usize>, new: &str, caret: usize) -> bool {
        let (before, after) = (&self.source[..range.start], &self.source[range.end..]);
        let letter = |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic());
        // A command's name ends where something else begins, and `\\[` is one thing.
        let next = if new.is_empty() { after } else { new };
        let first = (names(before) && letter(next)) || (before.ends_with("\\\\") && next.starts_with(['[', '*']));
        let last = !new.is_empty() && names(new) && letter(after);
        let source = [before, if first { " " } else { "" }, new, if last { " " } else { "" }, after].concat();
        let Some(map) = Map::new(&source) else { return false };
        if map.stops.is_empty() {
            return false;
        }
        self.remember();
        self.source = source;
        let at = range.start + usize::from(first) + caret;
        // Just past the brace of an empty box is that box.
        let hole = |r: &&Row| r.slot == Slot::Hole && r.start + 1 == at;
        self.at = map.rows.iter().find(hole).map_or_else(|| map.nearest(at), |r| r.start);
        self.anchor = None;
        self.map = Some(map);
        tex.clone_from(&self.source);
        true
    }

    /// Write `new` at the caret or over the selection.
    fn insert(&mut self, tex: &mut String, new: &str, caret: usize) -> bool {
        let Some(map) = &self.map else { return false };
        let over = match self.selection() {
            Some((source, _)) => source,
            None => match map.row(self.at).map(|r| &map.rows[r]) {
                Some(r) if r.slot == Slot::Hole => r.start..r.end,
                _ => self.at..self.at,
            },
        };
        self.write(tex, over, new, caret)
    }

    /// Type or paste words. A `\` starts LaTeX, which is the form's to take:
    /// what is left from there is returned.
    pub(crate) fn text<'a>(&mut self, tex: &mut String, text: &'a str) -> Option<&'a str> {
        for (i, c) in text.char_indices() {
            if c == '\\' && !self.in_words() {
                return Some(&text[i..]);
            }
            self.character(tex, c);
        }
        None
    }

    fn in_words(&self) -> bool {
        self.map.as_ref().is_some_and(|m| m.row(self.at).is_some_and(|r| m.rows[r].slot == Slot::Words))
    }

    fn character(&mut self, tex: &mut String, c: char) {
        let Some(map) = &self.map else { return };
        let Some(r) = map.row(self.at) else { return };
        let row = &map.rows[r];
        let mut buffer = [0; 4];
        if row.slot == Slot::Words {
            let new = words(c.encode_utf8(&mut buffer));
            if !new.is_empty() {
                self.insert(tex, &new, new.len());
            }
            return;
        }
        let nested = map.parent(r).is_some();
        let (blank, script, last) = (map.blank(r) || row.slot == Slot::Hole, row.slot == Slot::Script, self.at == row.end);
        let before = &self.source[row.start..self.at.max(row.start)];
        // The part right before the caret, for two keys that make one sign.
        let sign = map.index(r, self.at).checked_sub(1).map(|i| row.items[i]).filter(|i| i.end <= self.at).map(|i| (i.start..i.end, &self.source[i.start..i.end]));
        let twice = match (sign, c) {
            (Some((at, "<")), '=') => Some((at, r"\le")),
            (Some((at, ">")), '=') => Some((at, r"\ge")),
            (Some((at, "!")), '=') => Some((at, r"\ne")),
            (Some((at, "-")), '>') => Some((at, r"\to")),
            _ => None,
        };
        if let Some((at, new)) = twice.filter(|_| self.selection().is_none()) {
            self.write(tex, at, new, new.len());
            return;
        }
        match c {
            c if c.is_whitespace() => {
                // LaTeX spaces math by itself.
                if script && last && !blank && self.selection().is_none() {
                    self.leave();
                }
            }
            '^' | '_' => self.script(tex, c),
            '/' => self.fraction(tex),
            // Braces typed as in LaTeX: the box is there already.
            '{' if nested && blank => {}
            '}' if nested && before.matches("\\{").count() <= before.matches("\\}").count() => {
                self.leave();
            }
            '{' | '}' | '$' | '%' | '#' | '&' => {
                self.insert(tex, &format!("\\{c}"), 2);
            }
            '*' => {
                self.insert(tex, r"\cdot", 5);
            }
            '~' => {
                self.insert(tex, r"\sim", 4);
            }
            // It would end the brackets it is in.
            ']' if row.slot == Slot::Optional => {
                self.insert(tex, "{]}", 3);
            }
            c => {
                if self.insert(tex, c.encode_utf8(&mut buffer), c.len_utf8()) && c.is_ascii_alphabetic() {
                    self.name(tex);
                }
            }
        }
    }

    /// A name typed letter by letter becomes what it names: sin, pi, sqrt.
    fn name(&mut self, tex: &mut String) {
        /// Letters that hardly ever stand next to each other as factors.
        const GREEK: [&str; 14] = ["alpha", "beta", "gamma", "delta", "epsilon", "theta", "kappa", "lambda", "sigma", "omega", "phi", "psi", "rho", "pi"];
        let Some(map) = &self.map else { return };
        let Some(r) = map.row(self.at) else { return };
        let row = &map.rows[r];
        // Letters of an alphabet of their own, such as \mathrm{…}, stay.
        let styled = self.source[..row.start].strip_suffix('{').is_some_and(|s| s.rsplit('\\').next().is_some_and(|n| n.starts_with("math") || n.starts_with("bold")));
        let to = map.index(r, self.at);
        if styled || self.at != map.before(r, to) {
            return;
        }
        let mut run = String::new();
        let mut starts = Vec::new();
        for item in row.items[..to].iter().rev() {
            let word = &self.source[item.start..item.end];
            let function = word.strip_prefix('\\').filter(|w| FUNCTIONS.iter().any(|f| f.0 == *w));
            let one = word.len() == 1 && word.starts_with(|c: char| c.is_ascii_alphabetic());
            if !one && function.is_none() {
                break;
            }
            run.insert_str(0, function.unwrap_or(word));
            starts.push((run.clone(), item.start));
            // `\sin` and h: no longer name reaches past one.
            if function.is_some() || starts.len() == 8 {
                break;
            }
        }
        let end = self.at;
        let whole = starts.len();
        let found = starts.iter().enumerate().rev().find_map(|(i, (word, start))| {
            let alone = i + 1 == whole;
            let known = (word.len() > 2 || word == "ln") && !matches!(word.as_str(), "deg" | "dim" | "hom" | "inf" | "ker" | "sup" | "ctg" | "plim") && FUNCTIONS.iter().any(|f| f.0 == word);
            match word.as_str() {
                "sqrt" => Some((*start, r"\sqrt{}".to_owned(), 6)),
                "infinity" if alone => Some((*start, r"\infty".to_owned(), 6)),
                // The usual shapes of these are the \var ones, as on the buttons.
                "epsilon" | "phi" if alone => Some((*start, format!("\\var{word}"), word.len() + 4)),
                w if known || (alone && GREEK.contains(&w)) => Some((*start, format!("\\{w}"), w.len() + 1)),
                _ => None,
            }
        });
        if let Some((start, new, caret)) = found {
            if self.source[start..end] != new {
                self.write(tex, start..end, &new, caret);
            }
        }
    }

    /// The item before the caret that scripts can go on: its row and place.
    fn scripted(&self) -> Option<(usize, usize)> {
        let map = self.map.as_ref()?;
        let r = map.row(self.at)?;
        let i = map.index(r, self.at).checked_sub(1)?;
        let class = map.rows[r].items.get(i)?.class?;
        (!matches!(class, Class::Bin | Class::Rel | Class::Open | Class::Punct)).then_some((r, i))
    }

    /// `^` or `_`: a power or index on what is before the caret.
    fn script(&mut self, tex: &mut String, mark: char) {
        if let Some((source, _)) = self.selection() {
            let inner = self.source[source].to_owned();
            // Two scripts of a kind can't be on one thing.
            if !self.insert(tex, &format!("{inner}{mark}{{}}"), inner.len() + 2) {
                self.insert(tex, &format!("{{{inner}}}{mark}{{}}"), inner.len() + 4);
            }
            return;
        }
        // A power typed at the end of an index goes above it: x_1^2.
        if mark == '^' {
            if let Some(map) = &self.map {
                let index = |&r: &usize| self.at == map.rows[r].end && !map.blank(r) && self.mark_of(map, r).is_some_and(|m| self.source[m..].starts_with('_'));
                if map.row(self.at).filter(index).is_some() {
                    self.leave();
                }
            }
        }
        let (Some(on), Some(map)) = (self.scripted(), &self.map) else {
            self.insert(tex, &format!("{{}}{mark}{{}}"), 1);
            return;
        };
        let there = map.inside(on.0, on.1).into_iter().find(|&c| self.mark_of(map, c).is_some_and(|m| self.source[m..].starts_with(mark)));
        if let Some(c) = there {
            self.put(map.rows[c].end, false);
            return;
        }
        let at = self.at.min(map.rows[on.0].items[on.1].end);
        self.write(tex, at..at, &format!("{mark}{{}}"), 2);
    }

    /// Where the `^` or `_` of a script is.
    fn mark_of(&self, map: &Map, r: usize) -> Option<usize> {
        let before = self.source[..map.rows[r].start].strip_suffix('{')?.trim_end();
        (map.rows[r].slot == Slot::Script && before.ends_with(['^', '_'])).then(|| before.len() - 1)
    }

    /// `/`: what is before the caret goes over the line.
    fn fraction(&mut self, tex: &mut String) {
        let operand = self.selection().map(|(source, _)| source).or_else(|| self.operand());
        let Some(range) = operand else {
            self.insert(tex, r"\frac{}{}", 6);
            return;
        };
        let mut over = self.source[range.clone()].trim();
        // The line groups as well as brackets around all of it.
        if let Some(inner) = over.strip_prefix('(').and_then(|o| o.strip_suffix(')')).filter(|i| !i.contains(['(', ')'])) {
            over = inner;
        }
        let new = format!("\\frac{{{over}}}{{}}");
        let caret = new.len() - 1;
        self.write(tex, range, &new, caret);
    }

    /// What is multiplied right before the caret.
    fn operand(&self) -> Option<Range<usize>> {
        let map = self.map.as_ref()?;
        let r = map.row(self.at)?;
        let to = map.index(r, self.at);
        let items = &map.rows[r].items;
        if self.at != map.before(r, to) {
            return None;
        }
        let mut from = to;
        let mut closed = 0usize;
        while let Some(item) = from.checked_sub(1).map(|i| items[i]) {
            let large = || {
                let name = self.source[item.start..].strip_prefix('\\').unwrap_or_default();
                let name = &name[..name.bytes().take_while(u8::is_ascii_alphabetic).count()];
                !FUNCTIONS.iter().any(|f| f.0 == name)
            };
            match item.class {
                Some(Class::Close) if self.source[item.start..].starts_with([')', ']']) => closed += 1,
                Some(Class::Open) if closed > 0 => closed -= 1,
                _ if closed > 0 => {}
                None | Some(Class::Bin | Class::Rel | Class::Open | Class::Punct) => break,
                Some(Class::Op) if large() => break,
                Some(_) => {}
            }
            from -= 1;
        }
        // A bracket that was never opened stays outside.
        (from < to && closed == 0).then(|| items[from].start..items[to - 1].end)
    }

    /// One of the form's buttons: `part` goes around the selection, and typing
    /// goes on in its first empty box.
    pub(crate) fn part(&mut self, tex: &mut String, part: &str) {
        if self.in_words() {
            self.leave();
        }
        match part {
            "^{}" | "_{}" => return self.script(tex, if part.starts_with('^') { '^' } else { '_' }),
            r"^\circ" => {
                let new = r"^{\circ}";
                if self.scripted().is_none() || self.selection().is_some() || !self.insert(tex, new, new.len()) {
                    self.anchor = None;
                    self.insert(tex, r"\degree", 7);
                }
                return;
            }
            _ => {}
        }
        let empty = |s: &str| s.find("[]").or_else(|| s.find("{}")).map(|i| i + 1);
        let inner = self.copied().unwrap_or_default().to_owned();
        if !inner.is_empty() {
            if let Some(i) = part.find("{}") {
                let words = part.starts_with(r"\text");
                let mut around = part.to_owned();
                around.insert_str(i + 1, &inner);
                let caret = empty(&around).unwrap_or(around.len());
                if !words && self.insert(tex, &around, caret) {
                    return;
                }
            }
            self.at = self.selected().map_or(self.at, |s| s.end);
            self.anchor = None;
        }
        self.insert(tex, part, empty(part).unwrap_or(part.len()));
    }

    /// Paste LaTeX, or words among words. What can't be read or is too long
    /// changes nothing.
    pub(crate) fn paste(&mut self, tex: &mut String, text: &str) {
        let new = if self.in_words() { words(text) } else { braced(&super::dollars::tidy(text.trim())) };
        if !new.is_empty() {
            self.insert(tex, &new, new.len());
        }
    }

    /// Take out the selection.
    pub(crate) fn cut(&mut self, tex: &mut String) -> bool {
        let Some((source, _)) = self.selection() else { return false };
        self.remove(tex, source);
        true
    }

    /// Take out items of a row. A cell left empty keeps its place.
    fn remove(&mut self, tex: &mut String, range: Range<usize>) {
        let cell = self.map.as_ref().is_some_and(|m| m.rows.iter().any(|r| matches!(r.slot, Slot::Cell { .. }) && (r.items.first().map(|i| i.start), r.end) == (Some(range.start), range.end)));
        self.write(tex, range, if cell { "{}" } else { "" }, 0);
    }

    pub(crate) fn delete(&mut self, tex: &mut String) {
        if self.cut(tex) {
            return;
        }
        let Some(map) = &self.map else { return };
        let Some(r) = map.row(self.at) else { return };
        let Some(item) = map.rows[r].items.get(map.index(r, self.at)).filter(|i| i.start == self.at) else { return };
        let inside = map.next(self.at).filter(|&n| n < item.end && item.base != Some(n));
        match (inside, item.base) {
            (Some(at), _) => self.put(at, false),
            (None, Some(base)) => {
                let range = item.start..base;
                self.write(tex, range, "{}", 1);
            }
            (None, None) => {
                let range = item.start..item.end;
                self.remove(tex, range);
            }
        }
    }

    pub(crate) fn backspace(&mut self, tex: &mut String) {
        if self.cut(tex) {
            return;
        }
        let Some(map) = &self.map else { return };
        let Some(r) = map.row(self.at) else { return };
        let hole = map.rows[r].slot == Slot::Hole;
        let i = map.index(r, self.at);
        if hole || i == 0 {
            return self.backspace_at_start(tex, r);
        }
        let item = map.rows[r].items[i - 1];
        // After what scripts are on: that goes, and leaves a box.
        let (end, new) = if item.base == Some(self.at) { (self.at, "{}") } else { (item.end, "") };
        let inside = map.previous(self.at).filter(|&p| p > item.start && Some(p) != item.base);
        if self.source[item.start..end].ends_with('\'') && end > item.start + 1 {
            self.write(tex, end - 1..end, "", 0);
        } else if let Some(at) = inside {
            self.put(at, false);
        } else if new.is_empty() {
            self.remove(tex, item.start..end);
        } else {
            self.write(tex, item.start..end, new, 1);
        }
    }

    /// There is nothing before the caret in row `r`: an empty part goes, and
    /// one with something in it is left.
    fn backspace_at_start(&mut self, tex: &mut String, r: usize) {
        let Some(map) = &self.map else { return };
        let back = map.previous(self.at);
        // A box alone in a row is that row.
        let parent = map.parent(r);
        let r = match parent {
            Some((p, _)) if map.rows[r].slot == Slot::Hole && map.blank(p) => p,
            _ => r,
        };
        if let Slot::Cell { grid, row, .. } = map.rows[r].slot {
            let empty = |row: usize| map.rows.iter().enumerate().all(|(i, c)| !matches!(c.slot, Slot::Cell { grid: g, row: n, .. } if (g, n) == (grid, row)) || map.blank(i));
            let height = map.height(grid);
            if (0..height).all(empty) {
                let whole = map.parent(r).map_or(0..self.source.len(), |(p, i)| map.rows[p].items[i].start..map.rows[p].items[i].end);
                self.remove(tex, whole);
            } else if height > 1 && empty(row) {
                self.remove_row(tex, grid, row);
                if let Some(at) = back {
                    self.put(at.min(self.source.len()), false);
                }
            } else if let Some(at) = back {
                self.put(at, false);
            }
            return;
        }
        let Some((p, i)) = map.parent(r) else {
            // `{}` alone in the equation.
            if map.blank(r) && map.rows[r].start < map.rows[r].end {
                self.write(tex, 0..self.source.len(), "", 0);
            }
            return;
        };
        let item = map.rows[p].items[i];
        let rows = map.inside(p, i);
        let full: Vec<usize> = rows.iter().copied().filter(|&c| !map.blank(c) && map.rows[c].slot != Slot::Hole).collect();
        let row = &map.rows[r];
        // Something besides the parts that are rows: what the scripts are on.
        let based = item.base.is_some_and(|b| map.previous(b).is_none_or(|p| p <= item.start));
        if let Some(mark) = self.mark_of(map, r).filter(|_| map.blank(r) && (based || !full.is_empty())) {
            self.write(tex, mark..row.end + 1, "", 0);
        } else if full.is_empty() && !based {
            self.remove(tex, item.start..item.end);
        } else if row.slot == Slot::Optional && map.blank(r) {
            self.write(tex, row.start - 1..row.end + 1, "", 1);
        } else if full == [r] && item.base.is_none() && !matches!(row.slot, Slot::Script | Slot::Words) {
            // What was in it stays: a root or fraction around one thing.
            let inner = self.source[row.start..row.end].to_owned();
            self.write(tex, item.start..item.end, &inner, 0);
        } else if let Some(at) = back {
            self.put(at, false);
        }
    }

    /// Change the table the caret is in.
    pub(crate) fn change(&mut self, tex: &mut String, change: Change) {
        let Some(map) = &self.map else { return };
        let Some((_, (grid, row, column))) = map.cell(self.at) else { return };
        match change {
            Change::AddRow => {
                let cells = map.cells(grid, row);
                let Some(end) = cells.last().map(|c| c.end) else { return };
                let new = format!(" \\\\ {}", vec!["{}"; cells.len()].join(" & "));
                self.write(tex, end..end, &new, 5 + column.min(cells.len() - 1) * 5);
            }
            Change::AddColumn => {
                let ends: Vec<usize> = (0..map.height(grid)).filter_map(|r| {
                    let cells = map.cells(grid, r);
                    cells.get(column).or(cells.last()).map(|c| c.end)
                }).collect();
                let mut source = self.source.clone();
                for &end in ends.iter().rev() {
                    source.insert_str(end, " & {}");
                }
                let Some(end) = ends.get(row) else { return };
                let at = end + row * 5 + 4;
                self.replace(tex, &source, at);
            }
            Change::RemoveRow => {
                if map.height(grid) > 1 {
                    self.remove_row(tex, grid, row);
                }
            }
            Change::RemoveColumn => {
                let rows: Vec<Vec<&Row>> = (0..map.height(grid)).map(|r| map.cells(grid, r)).collect();
                if rows.iter().all(|r| r.len() < 2) {
                    return;
                }
                let mut source = self.source.clone();
                let mut at = 0;
                for (r, cells) in rows.iter().enumerate().rev() {
                    let range = match (column.checked_sub(1).and_then(|c| cells.get(c)), cells.get(column), cells.get(column + 1)) {
                        (Some(left), Some(cell), _) => left.end..cell.end,
                        (None, Some(cell), Some(right)) => cell.start..right.start,
                        _ => continue,
                    };
                    if r == row {
                        at = range.start;
                    } else if r < row {
                        at -= range.len();
                    }
                    source.replace_range(range, "");
                }
                self.replace(tex, &source, at);
            }
        }
    }

    fn remove_row(&mut self, tex: &mut String, grid: usize, row: usize) {
        let Some(map) = &self.map else { return };
        let cells = |r: usize| map.cells(grid, r);
        let (Some(first), Some(last)) = (cells(row).first().map(|c| c.start), cells(row).last().map(|c| c.end)) else { return };
        let range = match (cells(row + 1).first(), row.checked_sub(1).and_then(|r| cells(r).last().map(|c| c.end))) {
            (Some(next), _) => first..next.start,
            (None, Some(before)) => before..last,
            _ => return,
        };
        self.write(tex, range, "", 0);
    }

    /// All of the source at once.
    fn replace(&mut self, tex: &mut String, source: &str, at: usize) -> bool {
        self.write(tex, 0..self.source.len(), source, at)
    }

    /// Shift+Enter: a line under this one, or a row of the table it is in.
    pub(crate) fn new_line(&mut self, tex: &mut String) {
        self.anchor = None;
        let Some(map) = &self.map else { return };
        if map.cell(self.at).is_some() {
            return self.change(tex, Change::AddRow);
        }
        // Lines are the whole equation's.
        let Some(root) = (0..map.rows.len()).find(|&r| map.parent(r).is_none()).map(|r| &map.rows[r]) else { return };
        if root.items.is_empty() || map.blank(map.rows.len() - 1) {
            return;
        }
        let here = root.items.iter().map(|i| i.start).chain([root.end]).find(|&s| s >= self.at).unwrap_or(root.end);
        let (line, rest) = (self.source[..here].trim_end(), self.source[here..].trim());
        let rest = if rest.is_empty() { "{}" } else { rest };
        // Under each other at the first = or the like.
        let sign = root.items.iter().find(|i| i.start < here && i.class == Some(Class::Rel)).map(|i| i.start);
        let (start, end) = match sign {
            Some(at) => (format!("\\begin{{aligned}} {} &{} \\\\ {{}} & ", if at == 0 { "{}" } else { line[..at].trim_end() }, &line[at..]), "aligned"),
            None => (format!("\\begin{{gathered}} {line} \\\\ "), "gathered"),
        };
        let at = start.len() + usize::from(rest == "{}");
        self.replace(tex, &format!("{start}{rest} \\end{{{end}}}"), at);
    }
}

/// `text` as it is written in `\text{}`. What was copied from there is written
/// like that already.
fn words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let special = |c: char| matches!(c, '\\' | '{' | '}' | '$' | '%' | '#' | '&' | '_');
        match c {
            '\\' => {
                out.push('\\');
                out.push(chars.next_if(|&c| special(c)).unwrap_or('\\'));
            }
            c if special(c) => out.extend(['\\', c]),
            // It would be a space that lines don't break at.
            '~' => {}
            c if c.is_whitespace() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Whether `s` ends with the name of a command, which a letter would go on.
fn names(s: &str) -> bool {
    let word = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    // Not a new line or an escaped backslash before letters.
    word.len() < s.len() && word.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

#[cfg(test)]
mod tests;
