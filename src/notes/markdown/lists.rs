//! How list items nest, and moving them in and out a level.
//!
//! An item nests in the nearest item above it whose marker is at least two
//! columns further left. Every view of a note (formatted editing, reading,
//! print) takes an item's level from [`Nesting`], so they agree however far
//! an item's file indents it: two spaces, four, or a tab.
//!
//! [`shift`] writes what other Markdown apps read the same way: an item is
//! put level with the items beside it, or far enough in for its new parent's
//! marker, and only the spaces before a marker and the numbers of numbered
//! lists change.

use std::borrow::Cow;
use std::ops::Range;

use super::commands::{byte_at, byte_range};
use super::{classify, fenced_line, Block, Fences, List};
use crate::notes::lines::{apply, line_span, Edit};

/// Columns between a marker and the least one nested in it.
const STEP: usize = 2;
/// Under a numbered item: room for the marker up to `99.`, and what stricter
/// Markdown apps ask for.
const NUMBER_STEP: usize = 4;

/// The width of leading spaces and tabs, with tab stops every four columns
/// as in Markdown.
pub(crate) fn columns(ws: &str) -> usize {
    ws.chars().fold(0, |at, c| if c == '\t' { (at / 4 + 1) * 4 } else { at + 1 })
}

fn leading_ws(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// Whether a line at `column` is nested in an item whose marker is at
/// `marker`. `item`: the line is an item or quote itself.
fn nests(marker: usize, column: usize, item: bool) -> bool {
    if item { column >= marker + STEP } else { column > marker }
}

/// Follows a note's lines from its start and tells each list item's level.
#[derive(Clone, Debug, Default)]
pub(crate) struct Nesting {
    /// The items the next line may nest in: their marker's column and level.
    open: Vec<(usize, usize)>,
}

impl Nesting {
    /// The level of the list item or quote on `line`, 0 for the outermost,
    /// and `None` for any other line. For a code block, give its first line
    /// only, to [`Nesting::other`].
    pub(crate) fn line(&mut self, line: &str) -> Option<usize> {
        if line.trim().is_empty() {
            return None; // Blank lines never end a list.
        }
        let Block::Item(list, _) = classify(line).kind else {
            self.other(line);
            return None;
        };
        Some(self.item(line, list))
    }

    /// [`Nesting::line`] for a line known to be an item of this kind.
    pub(crate) fn item(&mut self, line: &str, list: List) -> usize {
        let column = columns(leading_ws(line));
        while self.open.last().is_some_and(|&(marker, _)| !nests(marker, column, true)) {
            self.open.pop();
        }
        // The first item of a list may itself be written indented.
        let level = self.open.last().map_or(column / STEP, |&(_, level)| level + 1);
        // Nothing nests in a quote.
        if list != List::Quote {
            self.open.push((column, level));
        }
        level
    }

    /// A line that is no item ends the items it isn't indented under.
    pub(crate) fn other(&mut self, line: &str) {
        let column = columns(leading_ws(line));
        while self.open.last().is_some_and(|&(marker, _)| !nests(marker, column, false)) {
            self.open.pop();
        }
    }

    /// How many items the next line may nest in.
    pub(crate) fn depth(&self) -> usize {
        self.open.len()
    }
}

/// What a line is to the lists around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Blank,
    /// The first line of a code block.
    Code,
    /// The other lines of a code block that aren't blank.
    InCode,
    CodeEnd,
    Text,
    Quote,
    /// `width`: from the marker to where a nested line may start. `number`:
    /// a numbered item's.
    Item { width: usize, number: Option<usize> },
}

struct Line<'a> {
    at: usize,
    ws: &'a str,
    column: usize,
    what: What,
}

impl Line<'_> {
    fn is_item(&self) -> bool {
        matches!(self.what, What::Item { .. } | What::Quote)
    }

    /// Whether the line says nothing about how lists nest.
    fn skipped(&self) -> bool {
        matches!(self.what, What::Blank | What::InCode | What::CodeEnd)
    }
}

/// A code block whose first line moves: its indentation before and after.
struct Code<'a> {
    old: &'a str,
    new: String,
    /// The code is at least as far in as the fence, so it can move too.
    whole: bool,
}

impl<'a> Code<'a> {
    /// The block that starts at line `i`, which gets the indentation `new`.
    fn new(lines: &[Line<'a>], i: usize, new: &str) -> Option<Self> {
        let old = lines[i].ws;
        let mut code = lines[i + 1..].iter().take_while(|l| matches!(l.what, What::Blank | What::InCode));
        (lines[i].what == What::Code && old != new)
            .then(|| Code { old, new: new.to_owned(), whole: code.all(|l| l.what == What::Blank || l.ws.starts_with(old)) })
    }

    /// The new indentation of one of its lines. Code keeps all it has beyond
    /// the fence's, and stays as it is when some of it is further out: it is
    /// the user's own text.
    fn carry(&self, line: &Line) -> Option<String> {
        match line.what {
            What::InCode if self.whole => Some(format!("{}{}", self.new, &line.ws[self.old.len()..])),
            What::CodeEnd if line.ws == self.old => Some(self.new.clone()),
            What::CodeEnd => Some(" ".repeat((line.column + columns(&self.new)).saturating_sub(columns(self.old)))),
            _ => None,
        }
    }
}

fn scan(text: &str) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut fence = Fences::default();
    let mut at = 0;
    for raw in text.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let opening = fence.is_none();
        let ws = leading_ws(line);
        let what = if fenced_line(line, &mut fence) {
            match () {
                _ if opening => What::Code,
                _ if fence.is_none() => What::CodeEnd,
                _ if line.trim().is_empty() => What::Blank,
                _ => What::InCode,
            }
        } else if line.trim().is_empty() {
            What::Blank
        } else {
            let b = classify(line);
            match b.kind {
                Block::Item(List::Quote, _) => What::Quote,
                Block::Item(list, _) => {
                    let marker = line[ws.len()..].bytes().take_while(|b| *b != b' ').count();
                    let gap = line[ws.len() + marker..].bytes().take_while(|b| *b == b' ').count();
                    // Text five or more columns in is code, which starts
                    // after one space.
                    let gap = if gap > 4 || line.len() == ws.len() + marker + gap { 1 } else { gap };
                    let number = (list == List::Number).then(|| line[ws.len()..ws.len() + marker - 1].parse().ok()).flatten();
                    What::Item { width: marker + gap, number }
                }
                _ => What::Text,
            }
        };
        out.push(Line { at, ws, column: columns(ws), what });
        at += raw.len();
    }
    out
}

/// An item the following lines may nest in, as it is written after a move.
struct Open<'a> {
    ws: Cow<'a, str>,
    column: usize,
    width: usize,
    number: bool,
}

/// The item being moved: the lines nested in it move along.
struct Moving {
    /// Its marker's column before and after.
    from: usize,
    to: usize,
    old_ws: String,
    new_ws: String,
}

impl Moving {
    /// The indentation of a line that moves along.
    fn carry(&self, line: &Line) -> String {
        let column = line.column + self.to - self.from;
        if let Some(rest) = line.ws.strip_prefix(self.old_ws.as_str()) {
            let kept = format!("{}{rest}", self.new_ws);
            if columns(&kept) == column {
                return kept;
            }
        }
        " ".repeat(column)
    }
}

/// Move the list items and quotes that `selection` touches one level in
/// (`deeper`) or out, each with everything nested in it, and number the
/// numbered lists that changes. Other lines, code and tables stay as they
/// are, and so does the number of lines. A selected item that is as far out
/// as it goes stays, and the ones nested in it can still move out.
///
/// An item nests in the item above it, so it goes at most one level deeper
/// than that one. The first item of a list can go one level in.
pub(crate) fn shift(text: &mut String, selection: Range<usize>, deeper: bool) -> Range<usize> {
    let r = byte_range(text, selection.clone());
    let span = line_span(text, &r);
    let before = text.clone();
    let lines = scan(&before);
    let tabs = lines.iter().any(|l| matches!(l.what, What::Item { .. }) && l.ws.contains('\t'));
    let mut edits = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    let mut moving: Option<Moving> = None;
    // The column of a selected item that had to stay: the ones beside it
    // stay too, so a block of items keeps its shape.
    let mut stuck: Option<usize> = None;
    let mut code: Option<Code> = None;
    for (i, line) in lines.iter().enumerate() {
        if line.skipped() {
            if let Some(ws) = code.as_ref().and_then(|c| c.carry(line)) {
                edits.push(Edit::replace(line.at, line.ws.len(), &ws));
            }
            continue;
        }
        let selected = line.is_item() && (span.start..=span.end).contains(&line.at);
        let mut ws = Cow::Borrowed(line.ws);
        match moving.take().filter(|m| nests(m.from, line.column, line.is_item())) {
            Some(m) => {
                ws = Cow::Owned(m.carry(line));
                moving = Some(m);
            }
            None if selected => {
                if stuck.is_some_and(|column| line.column < column) {
                    stuck = None;
                }
                let target = if stuck.is_some() { None } else { target(&open, line, deeper, tabs) };
                if target.is_none() && deeper {
                    stuck = Some(line.column);
                }
                if target.is_some() || deeper {
                    let new = target.unwrap_or_else(|| line.ws.to_owned());
                    moving = Some(Moving { from: line.column, to: columns(&new), old_ws: line.ws.to_owned(), new_ws: new.clone() });
                    ws = Cow::Owned(new);
                }
            }
            None => {
                if !line.is_item() {
                    stuck = None; // The next item starts another list.
                }
            }
        }
        if ws != line.ws {
            edits.push(Edit::replace(line.at, line.ws.len(), &ws));
        }
        code = Code::new(&lines, i, &ws);
        let column = columns(&ws);
        while open.last().is_some_and(|o| !nests(o.column, column, line.is_item())) {
            open.pop();
        }
        if let What::Item { width, number } = line.what {
            open.push(Open { ws, column, width, number: number.is_some() });
        }
    }
    if edits.is_empty() {
        return selection;
    }
    let selection = apply(text, r, edits);
    number(&before, text, selection, None)
}

/// The indentation `line` gets one level deeper or less deep, after the
/// items in `open`; `None` when it can't go there.
fn target(open: &[Open], line: &Line, deeper: bool, tabs: bool) -> Option<String> {
    let parents = open.iter().take_while(|o| nests(o.column, line.column, true)).count();
    if !deeper {
        if line.column == 0 {
            return None;
        }
        return Some(match parents.checked_sub(1) {
            Some(parent) => open[parent].ws.to_string(),
            None => " ".repeat((line.column / STEP).saturating_sub(1) * STEP),
        });
    }
    let Some(above) = open.get(parents) else {
        // The first of its list, or already right under its parent.
        return (parents == 0 && line.column < STEP).then(|| " ".repeat(STEP));
    };
    if parents == 0 && above.column >= line.column + STEP {
        // The first of its list is written further in.
        return Some(above.ws.to_string());
    }
    // Level with what is nested there already, else as far in as its marker
    // needs.
    if let Some(nested) = open.get(parents + 1) {
        return Some(nested.ws.to_string());
    }
    let tabbed = format!("{}\t", above.ws);
    if tabs && columns(&tabbed) >= above.column + above.width {
        return Some(tabbed);
    }
    let step = if above.number { above.width.max(NUMBER_STEP) } else { above.width };
    Some(" ".repeat(above.column + step))
}

/// For each line with a numbered item, the item before it in its list.
fn previous(lines: &[Line]) -> Vec<Option<usize>> {
    // The open items' marker columns, and the last numbered item there.
    let mut open: Vec<(usize, Option<usize>)> = Vec::new();
    let mut out = vec![None; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        if line.skipped() {
            continue;
        }
        let mut beside = None;
        while let Some(&(column, last)) = open.last().filter(|(column, _)| !nests(*column, line.column, line.is_item())) {
            beside = last.filter(|_| column < line.column + STEP);
            open.pop();
        }
        let What::Item { number, .. } = line.what else { continue };
        let here = number.map(|_| i);
        if here.is_some() {
            out[i] = beside;
        }
        open.push((line.column, here));
    }
    out
}

/// Finish making items numbered ones, in a `text` that had the same lines
/// `before`: what is nested in them moves in as far as their wider markers
/// need, and the numbers count level by level.
pub(crate) fn numbered(before: &str, text: &mut String, selection: Range<usize>) -> Range<usize> {
    numbered_from(before, text, selection, None)
}

/// [`numbered`], but line `typed` keeps the number it has, given on purpose,
/// and those after it go on from there.
pub(crate) fn numbered_from(before: &str, text: &mut String, selection: Range<usize>, typed: Option<usize>) -> Range<usize> {
    struct Parent {
        from: usize,
        to: usize,
        /// Where a line nested in it starts at the least, if it became a
        /// numbered item.
        inside: Option<usize>,
        /// How much further in what is nested in it goes, from the first
        /// line that needs it.
        extra: usize,
    }
    let mut edits = Vec::new();
    {
        let was = scan(before);
        let mut open: Vec<Parent> = Vec::new();
        let mut code: Option<Code> = None;
        let lines = scan(text);
        for (i, line) in lines.iter().enumerate() {
            if line.skipped() {
                if let Some(ws) = code.as_ref().and_then(|c| c.carry(line)) {
                    edits.push(Edit::replace(line.at, line.ws.len(), &ws));
                }
                continue;
            }
            while open.last().is_some_and(|p| !nests(p.from, line.column, line.is_item())) {
                open.pop();
            }
            let mut column = line.column;
            if let Some(parent) = open.last_mut() {
                column += parent.to - parent.from;
                if let Some(inside) = parent.inside.filter(|&inside| parent.extra == 0 && column < inside) {
                    parent.extra = inside.max(parent.to + NUMBER_STEP) - column;
                }
                column += parent.extra;
            }
            code = None;
            if column != line.column {
                let ws = " ".repeat(column);
                edits.push(Edit::replace(line.at, line.ws.len(), &ws));
                code = Code::new(&lines, i, &ws);
            }
            if let What::Item { width, number } = line.what {
                let made = number.is_some() && !matches!(was.get(i).map(|l| l.what), Some(What::Item { number: Some(_), .. }));
                open.push(Parent { from: line.column, to: column, inside: made.then_some(column + width), extra: 0 });
            }
        }
    }
    let selection = if edits.is_empty() {
        selection
    } else {
        let r = byte_range(text, selection);
        apply(text, r, edits)
    };
    number(before, text, selection, typed)
}

/// Number the items of `text` whose place in a numbered list isn't what it
/// was in `before`, a version with the same lines, and those that follow
/// them. Lists that nothing moved in or out of keep their numbers, whatever
/// they are. So does line `typed`.
fn number(before: &str, text: &mut String, selection: Range<usize>, typed: Option<usize>) -> Range<usize> {
    let mut edits = Vec::new();
    {
        let (was, now) = (scan(before), scan(text));
        if was.len() != now.len() {
            return selection;
        }
        let (was_after, now_after) = (previous(&was), previous(&now));
        let old = |i: usize| match was[i].what {
            What::Item { number, .. } => number,
            _ => None,
        };
        // Lists written "1. 1. 1." stay that way.
        let same = |i: usize| was_after[i].is_some_and(|p| old(p).is_some() && old(p) == old(i));
        let mut next = vec![None; was.len()];
        for (i, p) in was_after.iter().enumerate() {
            if let Some(p) = *p {
                next[p] = Some(i);
            }
        }
        // The last outermost item that wasn't numbered before: lines made a
        // numbered list count on past a table or code block between them.
        let mut made: Option<usize> = None;
        let mut new: Vec<Option<usize>> = vec![None; now.len()];
        for (i, line) in now.iter().enumerate() {
            let What::Item { number: Some(n), .. } = line.what else { continue };
            let value = match now_after[i] {
                _ if typed == Some(i) => n,
                Some(p) => match new[p] {
                    Some(last) if was_after[i] == Some(p) && old(i).is_some() => {
                        // The same neighbours: the same distance.
                        let from = old(p).unwrap_or(last);
                        if last == from { n } else { last.saturating_add(n.saturating_sub(from)) }
                    }
                    Some(last) if same(p) || same(i) || next[p].is_some_and(same) => last,
                    Some(last) => last.saturating_add(1),
                    None => n,
                },
                None if old(i).is_some() && was_after[i].is_none() => n,
                None if line.column < STEP && old(i).is_none() => made.map_or(1, |last| last.saturating_add(1)),
                None => 1,
            };
            if line.column < STEP && old(i).is_none() {
                made = Some(value);
            }
            new[i] = Some(value);
            if value != n {
                let at = line.at + line.ws.len();
                let digits = text[at..].bytes().take_while(u8::is_ascii_digit).count();
                edits.push(Edit::replace(at, digits, &value.to_string()));
            }
        }
    }
    if edits.is_empty() {
        return selection;
    }
    let r = byte_range(text, selection);
    apply(text, r, edits)
}

/// Enter on an empty item nested in another: the item goes one level out and
/// takes the kind of marker used there. `None` for an outermost item, which
/// Enter turns into plain text. Returns the caret, after the marker.
pub(crate) fn step_out(text: &mut String, caret: usize) -> Option<Range<usize>> {
    let at = byte_at(text, caret);
    let start = text[..at].rfind('\n').map_or(0, |n| n + 1);
    let marker_of = |text: &str, start: usize| {
        let line = text[start..].split(['\r', '\n']).next().unwrap_or("");
        let b = classify(line);
        start + b.indent..start + b.indent + b.prefix
    };
    let marker = {
        let lines = scan(text);
        let mut open: Vec<&Line> = Vec::new();
        let mut here = None;
        for line in lines.iter().filter(|l| !l.skipped()) {
            while open.last().is_some_and(|o| !nests(o.column, line.column, line.is_item())) {
                open.pop();
            }
            if line.at == start {
                here = Some(line);
                break;
            }
            if matches!(line.what, What::Item { .. }) {
                open.push(line);
            }
        }
        let here = here.filter(|l| l.column >= STEP)?;
        let What::Item { number, .. } = here.what else { return None };
        // Numbered items keep their numbers' style; the rest take the
        // marker of the item they were in, with an empty checkbox.
        open.last().filter(|p| !matches!((p.what, number), (What::Item { number: Some(_), .. }, Some(_)))).map(|parent| {
            let marker = &text[marker_of(text, parent.at)];
            if marker.ends_with("] ") { format!("{} [ ] ", &marker[..1]) } else { marker.to_owned() }
        })
    };
    shift(text, caret..caret, false);
    if let Some(marker) = marker {
        let before = text.clone();
        text.replace_range(marker_of(text, start), &marker);
        numbered(&before, text, 0..0);
    }
    let caret = text[..marker_of(text, start).end].chars().count();
    Some(caret..caret)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` after Tab (or Shift+Tab) with the text between the `|`s
    /// selected, or the caret at the only one, which show the selection left.
    fn press(text: &str, deeper: bool) -> String {
        let mut parts = text.split('|');
        let (a, b, c) = (parts.next().unwrap(), parts.next().unwrap(), parts.next());
        let start = a.chars().count();
        let selection = start..start + if c.is_some() { b.chars().count() } else { 0 };
        let mut s = format!("{a}{b}{}", c.unwrap_or(""));
        let lines = s.lines().count();
        let after = shift(&mut s, selection, deeper);
        assert_eq!(s.lines().count(), lines);
        let bytes = byte_range(&s, after);
        if c.is_some() {
            s.insert(bytes.end, '|');
        }
        s.insert(bytes.start, '|');
        s
    }

    fn tab(text: &str) -> String {
        press(text, true)
    }

    fn back(text: &str) -> String {
        press(text, false)
    }

    fn levels(text: &str) -> Vec<Option<usize>> {
        let mut nesting = Nesting::default();
        text.lines().map(|l| nesting.line(l)).collect()
    }

    #[test]
    fn an_item_nests_in_the_one_above_wherever_the_caret_is() {
        for caret in ["- a\n|- b", "- a\n-| b", "- a\n- |b", "- a\n- b|"] {
            let nested = tab(caret);
            assert_eq!(nested.replace('|', ""), "- a\n  - b", "{caret}");
            assert_eq!(tab(&nested), nested, "no deeper than one below the item above");
            assert_eq!(back(&nested).replace('|', ""), "- a\n- b");
        }
        assert_eq!(tab("- [ ] a\n- [x] b|"), "- [ ] a\n  - [x] b|");
        assert_eq!(tab("- a\n  - b\n- c|"), "- a\n  - b\n  - c|");
        assert_eq!(tab("- a\n  - b\n  - c|"), "- a\n  - b\n    - c|");
        // The first item of a list goes one level in and no further.
        assert_eq!(tab("Text\n- a|"), "Text\n  - a|");
        assert_eq!(tab("Text\n  - a|"), "Text\n  - a|");
        assert_eq!(back("Text\n  - a|"), "Text\n- a|");
        assert_eq!(back("- a|"), "- a|");
    }

    #[test]
    fn what_is_nested_in_an_item_moves_with_it() {
        let text = "- a\n- b|\n  - c\n    - d\n\n    more of c\n- e";
        let moved = "- a\n  - b|\n    - c\n      - d\n\n      more of c\n- e";
        assert_eq!(tab(text), moved);
        assert_eq!(back(moved), text);
        // Code in an item moves as a whole.
        let text = "- a\n- b|\n  ```\n  x\n\n      y\n  \tz\n  ```\n  - c";
        let moved = "- a\n  - b|\n    ```\n    x\n\n        y\n    \tz\n    ```\n    - c";
        assert_eq!(tab(text), moved);
        assert_eq!(back(moved), text);
        assert_eq!(tab("1. a\n2. b|\n   ```\n   x\n   ```\n   1. c"), "1. a\n    1. b|\n       ```\n       x\n       ```\n       1. c");
        assert_eq!(tab("- a\n- b|\n  > ```\n  > # x\n  > ```"), "- a\n  - b|\n    > ```\n    > # x\n    > ```");
        assert_eq!(tab("- a\n- b|\n  ```\n  x\n  \t```\n- c"), "- a\n  - b|\n    ```\n    x\n      ```\n- c", "still ends the code");
        // Code further out than its fence stays as it was written.
        let text = "- a\n- b|\n  ```\nall:\n\tcc x\n    y\n  ```\n  - c";
        let moved = "- a\n  - b|\n    ```\nall:\n\tcc x\n    y\n    ```\n    - c";
        assert_eq!(tab(text), moved);
        assert_eq!(back(moved), text);
        // Beside an item written further in: under it at once.
        assert_eq!(tab("- a\n    - b\n  - c|"), "- a\n    - b\n      - c|");
        // The items after it nest in an item that moves out, as they read.
        assert_eq!(back("- a\n  - b|\n  - c\n- d"), "- a\n- b|\n  - c\n- d");
    }

    #[test]
    fn selected_items_move_together_and_keep_their_shape() {
        assert_eq!(tab("- a\n- |b\n- c|\n- d"), "- a\n  - |b\n  - c|\n- d");
        assert_eq!(tab("- a\n  - |b\n  - c|\n- d"), "- a\n  - |b\n  - c|\n- d", "b can't go deeper, so c doesn't nest in it");
        assert_eq!(back("- a\n  - |b\n  - c|\n- d"), "- a\n- |b\n- c|\n- d");
        assert_eq!(tab("- a\n- |b\n  - c\n- d|"), "- a\n  - |b\n    - c\n  - d|");
        // A whole list, with text and code between its items and a second list.
        assert_eq!(tab("|- a\n  - b\n- c|"), "|  - a\n    - b\n  - c|");
        assert_eq!(tab("|  - a\n    - b\n  - c|"), "|  - a\n    - b\n  - c|");
        assert_eq!(back("|  - a\n    - b\n  - c|"), "|- a\n  - b\n- c|");
        assert_eq!(tab("- z\n|- a\n```\n- code\n```\ntext\n- b|"), "- z\n|  - a\n```\n- code\n```\ntext\n  - b|");
        // Out, the outermost items stay and the ones nested in them move.
        assert_eq!(back("|- a\n  - b\n    - c\n  - d|"), "|- a\n- b\n  - c\n- d|");
        assert_eq!(back("|- a\n- b\n  - c\n- d|"), "|- a\n- b\n- c\n- d|");
        assert_eq!(back("|1. a\n    1. b\n    2. c|\n2. d"), "|1. a\n2. b\n3. c|\n4. d");
        // The line a selection only reaches the start of stays.
        assert_eq!(tab("- a\n|- b\n|- c"), "- a\n|  - b\n|- c");
    }

    #[test]
    fn numbers_follow_the_lists_items_leave_and_join() {
        assert_eq!(tab("1. a\n2. b|\n3. c\n4. d"), "1. a\n    1. b|\n2. c\n3. d");
        assert_eq!(tab("1. a\n    1. b\n2. c|\n3. d"), "1. a\n    1. b\n    2. c|\n2. d");
        assert_eq!(back("1. a\n    1. b\n    2. c|\n    3. d\n2. e"), "1. a\n    1. b\n2. c|\n    1. d\n3. e");
        // A nested bullet leaves the numbers around it to go on.
        assert_eq!(tab("1. a\n- b|\n2. c"), "1. a\n    - b|\n2. c");
        // Lists nothing moved in or out of keep numbers of their own.
        assert_eq!(tab("5. x\n9. y\n\ntext\n\n- a\n- b|\n\ntext\n\n3) z\n3) w"), "5. x\n9. y\n\ntext\n\n- a\n  - b|\n\ntext\n\n3) z\n3) w");
        assert_eq!(tab("1. a\n1. b\n1. c|\n1. d"), "1. a\n1. b\n    1. c|\n1. d");
        assert_eq!(back("1. a\n    1. x|\n1. b\n1. c"), "1. a\n1. x|\n1. b\n1. c");
        assert_eq!(tab("7) a\n8) b\n    3) c\n9) d|"), "7) a\n8) b\n    3) c\n    4) d|");
        // Nine to ten: the caret stays in its word.
        let nine: String = (1..=9).map(|n| format!("{n}. x\n")).collect();
        assert_eq!(back(&format!("{nine}    - y\n    1. z|z\n10. w")), format!("{nine}    - y\n10. z|z\n11. w"));
        // Too long for a number: left as it is.
        let long = "99999999999999999999999";
        assert_eq!(tab(&format!("{long}. a\n1. b|")), format!("{long}. a\n    1. b|").replace("    ", &" ".repeat(25)));
    }

    #[test]
    fn a_list_keeps_the_indentation_it_is_written_with() {
        assert_eq!(tab("- a\n\t- b\n- c|"), "- a\n\t- b\n\t- c|");
        assert_eq!(tab("- a\n\t- b\n\t- c|"), "- a\n\t- b\n\t\t- c|");
        assert_eq!(tab("- a\n\t- b\n- c|\n\t- d"), "- a\n\t- b\n\t- c|\n\t\t- d");
        assert_eq!(back("- a\n\t- b|\n\t\t- c"), "- a\n- b|\n\t- c");
        assert_eq!(tab("- a\n    - b\n- c|"), "- a\n    - b\n    - c|");
        assert_eq!(tab("- a\r\n- b|\r\n  - c\r\n"), "- a\r\n  - b|\r\n    - c\r\n");
        // Under a marker with more room after it, as other apps read it.
        assert_eq!(tab("-   a\n- b|"), "-   a\n    - b|");
        assert_eq!(tab("100. a\n- b|"), "100. a\n     - b|");
    }

    #[test]
    fn code_tables_and_text_stay() {
        for text in ["```\n- a\n- b|\n```", "a\nb|", "  a|", "\\- a|"] {
            assert_eq!(tab(text), text);
            assert_eq!(back(text), text);
        }
        let mut s = "- a\n- b\n| - x | y |\n| --- | --- |\n| - z | |\n".to_owned();
        let all = 0..s.chars().count();
        shift(&mut s, all, true);
        assert_eq!(s, "  - a\n  - b\n| - x | y |\n| --- | --- |\n| - z | |\n");
        // A quote nests in a list item, and nothing nests in a quote.
        assert_eq!(tab("- a\n> q|\n- b"), "- a\n  > q|\n- b");
        assert_eq!(levels("> q\n  - b\n- c\n  > d"), [Some(0), Some(1), Some(0), Some(1)]);
    }

    #[test]
    fn levels_come_from_the_items_above_not_the_spaces() {
        assert_eq!(levels("- a\n    - b\n        - c\n    - d\n- e"), [0, 1, 2, 1, 0].map(Some));
        assert_eq!(levels("- a\n\t- b\n\t\t- c"), [0, 1, 2].map(Some));
        assert_eq!(levels("1. a\n   - b\n10. c\n    - d"), [0, 1, 0, 1].map(Some));
        assert_eq!(levels("- a\n - b"), [Some(0), Some(0)], "one space doesn't nest");
        assert_eq!(levels("- a\n\n  more\n\n  - b\ntext\n  - c"), [Some(0), None, None, None, Some(1), None, Some(1)]);
    }

    #[test]
    fn stepping_out_takes_the_marker_used_there() {
        let out = |text: &str| {
            let mut s = text.replace('|', "");
            let caret = text.split('|').next().unwrap().chars().count();
            step_out(&mut s, caret).map(|at| {
                let b = byte_at(&s, at.start);
                s.insert(b, '|');
                s
            })
        };
        assert_eq!(out("- a\n  - b\n  - |").as_deref(), Some("- a\n  - b\n- |"));
        assert_eq!(out("1. a\n    - b\n    - |\n2. c").as_deref(), Some("1. a\n    - b\n2. |\n3. c"));
        assert_eq!(out("1. a\n    1. b\n    2. |\n2. c").as_deref(), Some("1. a\n    1. b\n2. |\n3. c"));
        assert_eq!(out("1. a\n    - |\n      - c").as_deref(), Some("1. a\n2. |\n    - c"));
        assert_eq!(out("* [x] a\r\n  - |\r\n").as_deref(), Some("* [x] a\r\n* [ ] |\r\n"));
        assert_eq!(out("é\n  - [x] |").as_deref(), Some("é\n- [x] |"));
        assert_eq!(out("- a\n- |"), None);
        assert_eq!(out("- a\n  > |"), None);
    }
}
