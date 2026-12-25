//! Selections that run over more than one field: several lines, a table's
//! cells, or lines with a table, code block, picture or divider between them.
//!
//! Every operation works on the note's Markdown: whole lines go or are
//! copied exactly as written, and only the lines a selection cuts through
//! are written again, by the same rules as typing in them.
use super::{
    line_text, line_with, list_number, markdown_with, rebuild_row, renumber, Caret, Change, Content, Doc, Empties, FieldKey, FieldKind, Kind, LineParts,
    LineStyle, Part, Rich,
};
use crate::notes::images::links::{apply, Edit};
use crate::notes::lines;
use crate::notes::markdown::{classify, is_fence_line, List};
use std::ops::Range;

/// A place in the note: a field and a caret position in it. A divider or a
/// line of pictures has no field: it is its block at 0, and always counts as
/// a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Spot {
    pub key: FieldKey,
    pub at: usize,
}

impl Spot {
    pub(crate) fn new(key: FieldKey, at: usize) -> Self {
        Self { key, at }
    }
}

/// What is selected between two places, in either order. Inside one table it
/// is the rectangle of cells with the two ends at its corners; a table
/// reached from outside is selected as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Span {
    /// Where selecting started.
    pub anchor: Spot,
    /// The end that moves.
    pub head: Spot,
    /// The whole note, chosen as such (Select all): its markers go too,
    /// even in a note of one line, one table or one block of code.
    pub all: bool,
}

impl Span {
    pub(crate) fn new(anchor: Spot, head: Spot) -> Self {
        Self { anchor, head, all: false }
    }

    /// Everything in the note.
    pub(crate) fn whole(doc: &Doc) -> Self {
        let last = doc.blocks.len().saturating_sub(1);
        let end = doc.last_field(last).unwrap_or(FieldKey::body(last));
        Self { anchor: Spot::new(FieldKey::body(0), 0), head: Spot::new(end, doc.rich(end).len()), all: true }
    }

    /// Cells of one table are never the whole note, only themselves.
    fn is_whole(&self, doc: &Doc) -> bool {
        self.all || self.cells().is_none() && self.ends() == Self::whole(doc).ends()
    }

    /// Both ends, the earlier one first.
    pub(crate) fn ends(&self) -> (Spot, Spot) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    /// The blocks it touches.
    pub(crate) fn blocks(&self) -> std::ops::RangeInclusive<usize> {
        let (start, end) = self.ends();
        start.key.block..=end.key.block
    }

    /// The rows and columns selected, when both ends are in one table.
    pub(crate) fn cells(&self) -> Option<(Range<usize>, Range<usize>)> {
        let (a, b) = (self.anchor.key, self.head.key);
        (a.block == b.block && !self.all).then(|| (a.row.min(b.row)..a.row.max(b.row) + 1, a.col.min(b.col)..a.col.max(b.col) + 1))
    }

    /// The visible characters of field `key` selected (to `usize::MAX` for
    /// its end), or `None` for a field outside. `cell`: it is a table's.
    pub(crate) fn in_field(&self, key: FieldKey, cell: bool) -> Option<Range<usize>> {
        if !self.blocks().contains(&key.block) {
            return None;
        }
        if let Some((rows, cols)) = self.cells() {
            return (rows.contains(&key.row) && cols.contains(&key.col)).then_some(0..usize::MAX);
        }
        let (start, end) = self.ends();
        if cell {
            return Some(0..usize::MAX);
        }
        let from = if key.block == start.key.block { start.at } else { 0 };
        let to = if key.block == end.key.block { end.at } else { usize::MAX };
        Some(from..to)
    }

    /// The fields it covers with their selected visible characters, in the
    /// note's order. Dividers and lines of pictures have none.
    pub(crate) fn fields(&self, doc: &Doc) -> Vec<(FieldKey, Range<usize>)> {
        self.each_field(doc).collect()
    }

    /// [`Self::fields`] one at a time, for a look at the first few of many.
    pub(crate) fn each_field<'a>(&'a self, doc: &'a Doc) -> impl Iterator<Item = (FieldKey, Range<usize>)> + 'a {
        let keys = self.blocks().flat_map(|block| {
            let (cell, rows) = match doc.blocks.get(block).map(|b| &b.kind) {
                Some(Kind::Table(t)) => (true, t.rows.iter().map(|r| r.cells.len().min(t.cols)).collect()),
                Some(Kind::Text(_) | Kind::Code(_) | Kind::Raw) => (false, vec![1]),
                Some(Kind::Rule | Kind::Image | Kind::Equation(_)) | None => (false, Vec::new()),
            };
            rows.into_iter().enumerate().flat_map(move |(row, cols)| (0..cols).map(move |col| (FieldKey { block, row, col }, cell)))
        });
        keys.filter_map(|(key, cell)| {
            let r = self.in_field(key, cell)?;
            let n = doc.rich(key).len();
            Some((key, r.start.min(n)..r.end.min(n)))
        })
    }

    /// The note's bytes it covers. An end at the start of a line takes the
    /// line's marker in.
    pub(crate) fn source(&self, doc: &Doc) -> Range<usize> {
        if self.all {
            return 0..doc.src.len();
        }
        let (start, end) = self.ends();
        let (Some(first), Some(last)) = (doc.blocks.get(start.key.block), doc.blocks.get(end.key.block)) else { return 0..0 };
        let whole = |k: &Kind| matches!(k, Kind::Rule | Kind::Image | Kind::Equation(_) | Kind::Table(_)) && self.cells().is_none();
        let from = if start.at == 0 && start.key == FieldKey::body(start.key.block) || whole(&first.kind) {
            first.range.start
        } else {
            doc.offset(start.key, start.at)
        };
        let to = if whole(&last.kind) {
            last.range.end
        } else if end.at == 0 && end.key == FieldKey::body(end.key.block) {
            last.range.start
        } else {
            doc.offset(end.key, end.at)
        };
        from..to.max(from)
    }
}

/// What deleting leaves of the block at one end of a selection.
enum Rest {
    Nothing,
    Line,
    /// The code or source left, as Markdown.
    Code(String),
}

/// What is left of `block` when only visible characters `keep` stay.
/// `all`: the selection takes in every character it has.
fn rest(doc: &Doc, block: usize, keep: Range<usize>, all: bool) -> Rest {
    let key = FieldKey::body(block);
    match doc.blocks.get(block).map(|b| &b.kind) {
        Some(Kind::Text(_)) => Rest::Line,
        Some(Kind::Code(_) | Kind::Raw) if !all => Rest::Code(code_part(doc, key, keep)),
        _ => Rest::Nothing,
    }
}

/// Lines `keep` (visible characters) of a code block, in a block of its own
/// kind.
fn code_part(doc: &Doc, key: FieldKey, keep: Range<usize>) -> String {
    let code = doc.rich(key).content.slice(keep).text;
    let own = &doc.src[doc.blocks[key.block].range.clone()];
    if matches!(doc.blocks[key.block].kind, Kind::Raw) {
        return code;
    }
    Doc::parse(own).replace_field(FieldKey::body(0), &code)
}

/// The line left where a selection from `start` in one line to `end` in
/// another is gone, with the marker of the line that lives on.
fn joined_line(doc: &Doc, start: Spot, end: Spot) -> String {
    let (Some(up), Some(low)) = (doc.line(start.key.block), doc.line(end.key.block)) else { return String::new() };
    let (up_rich, low_rich) = (doc.rich(start.key), doc.rich(end.key));
    let mut want = up_rich.content.slice(0..start.at);
    want.append(&low_rich.content.slice(end.at..low_rich.len()));
    // A line selected from its start is gone; what's left is the last line's.
    let lower = start.at == 0 && end.at < low_rich.len();
    let (key, parts): (FieldKey, &LineParts) = if lower { (end.key, low) } else { (start.key, up) };
    let mut prefix = doc.src[doc.blocks[key.block].range.start..parts.content.start].to_owned();
    if lower && up.style.list == Some(List::Number) && low.style.list == up.style.list && low.style.indent == up.style.indent {
        // It takes the first line's place in the list, number and all.
        let own = &doc.src[doc.blocks[start.key.block].range.start..up.content.start];
        prefix = with_number(&prefix, list_number(own));
    }
    let (up_src, low_src) = (doc.field_source(start.key), doc.field_source(end.key));
    let mut cands = Vec::new();
    for a in up_rich.gap(start.at) {
        for b in low_rich.gap(end.at) {
            cands.push(format!("{}{}", &up_src[..a], &low_src[b..]));
        }
    }
    let after = left_after(&low_rich, end.at).into_iter().map(|(at, src)| (start.at + at, src)).collect();
    left_line(doc, parts, key, &prefix, want, start.at, [left_before(&up_rich, start.at), after], cands)
}

/// The links and pictures without text that stay in a line cut from `at` to
/// its end: those at the caret do, but not those of a line gone whole.
fn left_before(line: &Rich, at: usize) -> Vec<(usize, String)> {
    if at > 0 { line.empties_in(0..at + 1, 0) } else { Vec::new() }
}

/// The same for a line cut from its start to `at`.
fn left_after(line: &Rich, at: usize) -> Vec<(usize, String)> {
    if at == 0 || at < line.len() { line.empties_in(at..usize::MAX, 0) } else { Vec::new() }
}

/// Line `key` once only `want` is left of it, cut at `at`, with `kept`, the
/// links and pictures without text before and after the cut.
#[allow(clippy::too_many_arguments)]
fn left_line(
    doc: &Doc,
    parts: &LineParts,
    key: FieldKey,
    prefix: &str,
    mut want: Content,
    at: usize,
    kept: [Vec<(usize, String)>; 2],
    mut cands: Vec<String>,
) -> String {
    let suffix = &doc.src[parts.content.end..doc.blocks[key.block].range.end];
    let below = !kept[0].is_empty();
    let mut empties = Empties::just(kept.concat());
    let mut cut = at..at;
    if !doc.keeps_lead(key) {
        super::drop_lead(&mut want, &mut cands, &mut cut, &mut empties);
    }
    if let Some(pictures) = super::pictures_alone(parts.style, &want, &empties.kept) {
        return super::beside(&pictures, below, doc.newline);
    }
    let want = want.normalized();
    let with = |want: &Content| line_with(prefix, suffix, parts.style, want, &empties, &cands);
    // Else with the code or link it was cut in as plain text.
    with(&want)
        .or_else(|| super::typed_plain(&want, cut).iter().find_map(with))
        .unwrap_or_else(|| line_text(prefix, suffix, parts.style, &want, &empties, &cands))
}

/// A numbered item's prefix with `number` in place of its own.
pub(crate) fn with_number(prefix: &str, number: Option<usize>) -> String {
    let Some(number) = number else { return prefix.to_owned() };
    let indent = prefix.len() - prefix.trim_start().len();
    let digits = prefix[indent..].bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return prefix.to_owned();
    }
    format!("{}{number}{}", &prefix[..indent], &prefix[indent + digits..])
}

/// The note without what `span` covers: the lines at its ends become one
/// (the first line's kind, or the last one's when the first is gone from its
/// start), what lies between goes, and cells of one table are emptied. A
/// code block keeps the lines outside the selection.
pub(crate) fn delete_span(doc: &Doc, span: &Span) -> Change {
    let (start, end) = span.ends();
    if span.is_whole(doc) {
        return Change { text: String::new(), caret: Caret::Field(FieldKey::body(0), 0) };
    }
    if let Some((rows, cols)) = span.cells() {
        let caret = Caret::Field(FieldKey { block: start.key.block, row: rows.start, col: cols.start }, 0);
        return Change { text: clear_cells(doc, start.key.block, rows, cols), caret };
    }
    let (first, last) = (start.key.block, end.key.block);
    let last_len = doc.rich(end.key).len();
    let upper = rest(doc, first, 0..start.at, start.at == 0);
    let lower = rest(doc, last, end.at..last_len, end.at >= last_len);
    let nl = doc.newline;
    let kept = !matches!(upper, Rest::Nothing);
    // Only one of the ends is a line: cut it by itself.
    let line_of = |cut: Spot, from_start: bool| {
        let Some(parts) = doc.line(cut.key.block) else { return String::new() };
        let (rich, src) = (doc.rich(cut.key), doc.field_source(cut.key));
        let (want, kept) = if from_start {
            (rich.content.slice(cut.at..rich.len()), [Vec::new(), left_after(&rich, cut.at)])
        } else {
            (rich.content.slice(0..cut.at), [left_before(&rich, cut.at), Vec::new()])
        };
        let cands = rich.gap(cut.at).into_iter().map(|p| if from_start { &src[p..] } else { &src[..p] }.to_owned()).collect();
        let prefix = &doc.src[doc.blocks[cut.key.block].range.start..parts.content.start];
        left_line(doc, parts, cut.key, prefix, want, if from_start { 0 } else { cut.at }, kept, cands)
    };
    let new = match (upper, lower) {
        (Rest::Line, Rest::Line) => joined_line(doc, start, end),
        (Rest::Line, Rest::Code(code)) => format!("{}{nl}{code}", line_of(start, false)),
        (Rest::Line, Rest::Nothing) => line_of(start, false),
        (Rest::Code(code), Rest::Line) => format!("{code}{nl}{}", line_of(end, true)),
        (Rest::Code(a), Rest::Code(b)) => format!("{a}{nl}{b}"),
        (Rest::Code(code), Rest::Nothing) | (Rest::Nothing, Rest::Code(code)) => code,
        (Rest::Nothing, Rest::Line) => line_of(end, true),
        // An empty line to go on in.
        (Rest::Nothing, Rest::Nothing) => String::new(),
    };
    let at = doc.blocks[first].range.start;
    let mut caret = Caret::Field(FieldKey::body(first), if kept { start.at } else { 0 });
    if let Some(pictures) = new.split(nl).next().filter(|line| doc.line(first).is_some() && super::pictures_line(line)) {
        // In the empty line below pictures left alone.
        caret = Caret::Source(at + pictures.len() + nl.len());
    }
    let mut text = format!("{}{new}{}", &doc.src[..at], &doc.src[doc.blocks[last].range.end..]);
    let numbered = |b: usize| doc.line(b).is_some_and(|p| p.style.list == Some(List::Number));
    if numbered(first) || numbered(last) {
        let line = doc.line_index(at);
        // From the item above when there is one, else from this line.
        let from = if first > 0 && numbered(first - 1) { line - 1 } else { line };
        text = renumber(&text, from);
    }
    Change { text, caret }
}

/// The note with the cells in `rows` and `cols` of table `block` emptied.
fn clear_cells(doc: &Doc, block: usize, rows: Range<usize>, cols: Range<usize>) -> String {
    let Some(table) = doc.table(block) else { return doc.src.clone() };
    let edits: Vec<Edit> = table.rows[rows.start.min(table.rows.len())..rows.end.min(table.rows.len())]
        .iter()
        .map(|row| {
            let new = rebuild_row(&doc.src[row.line.clone()], |cells| {
                let n = cells.len();
                cells[cols.start.min(n)..cols.end.min(n)].fill("  ".to_owned());
            });
            Edit { range: row.line.clone(), text: new }
        })
        .collect();
    apply(&doc.src, &edits)
}

/// What a copy of `span` puts on the clipboard: the note's Markdown, whole
/// lines as they are written, or some of a table's cells as rows of text
/// with tabs between them, the way spreadsheets exchange them.
pub(crate) fn copy_span(doc: &Doc, span: &Span) -> String {
    if span.is_whole(doc) {
        return doc.src.clone();
    }
    let (start, end) = span.ends();
    let (Some(first), Some(last)) = (doc.blocks.get(start.key.block), doc.blocks.get(end.key.block)) else { return String::new() };
    if let Some((rows, cols)) = span.cells() {
        let all = doc.table(start.key.block).is_some_and(|t| rows == (0..t.rows.len()) && cols == (0..t.cols));
        if all {
            return doc.src[first.range.clone()].to_owned();
        }
        let cell = |row, col| {
            let key = FieldKey { block: start.key.block, row, col };
            super::copy_cell(doc, key).replace('\t', " ")
        };
        let row = |row| cols.clone().map(|col| cell(row, col)).collect::<Vec<_>>().join("\t");
        return rows.map(row).collect::<Vec<_>>().join(doc.newline);
    }
    let mut out = String::new();
    match &first.kind {
        Kind::Text(_) if start.at > 0 => {
            let rich = doc.rich(start.key);
            let part = rich.content.slice(start.at..rich.len()).normalized();
            // A line of its own now, so "- " in it must not become an item's.
            out.push_str(&super::render_line(LineStyle::default(), 0, Some(""), &part, rich.empties_in(start.at + 1..usize::MAX, 1), Vec::new()));
        }
        Kind::Code(_) | Kind::Raw if start.at > 0 => out.push_str(&code_part(doc, start.key, start.at..usize::MAX)),
        _ => out.push_str(&doc.src[first.range.clone()]),
    }
    out.push_str(&doc.src[first.range.end..last.range.start]);
    match &last.kind {
        // Only the line break before it is selected.
        Kind::Text(_) if end.at == 0 => {}
        Kind::Text(parts) if end.at < doc.rich(end.key).len() => {
            out.push_str(&doc.src[last.range.start..parts.content.start]);
            let rich = doc.rich(end.key);
            let more = rich.empties_in(0..end.at, 0);
            out.push_str(&markdown_with(&rich.content.slice(0..end.at).normalized(), &more));
        }
        Kind::Code(_) | Kind::Raw if end.at < doc.rich(end.key).len() => {
            // Up to the start of a line: only the lines before it.
            let code = doc.rich(end.key).content.slice(0..end.at).text;
            let newline = ["\r\n", "\n"].iter().find(|nl| code.ends_with(**nl)).map_or(0, |nl| nl.len());
            if end.at > 0 {
                out.push_str(&code_part(doc, end.key, 0..end.at - newline));
            }
        }
        _ => out.push_str(&doc.src[last.range.clone()]),
    }
    out
}

/// Pasted Markdown whose first line has a marker of its own ("- milk") as it
/// goes on with a text line, without the marker, or `None` when it goes in
/// as it is.
pub(crate) fn joining<'a>(doc: &Doc, key: FieldKey, pasted: &'a str) -> Option<&'a str> {
    let first = pasted.split('\n').next().unwrap_or("").trim_end_matches('\r');
    let own = super::parse_line(first);
    let listed = doc.line(key.block)?.style.list.is_some();
    let marker = own.style != LineStyle::default() && !is_fence_line(first);
    (marker && (listed || pasted.contains('\n'))).then(|| &pasted[own.content.start..])
}

/// Paste such Markdown into a text line, or `None` when it goes in as it is. An item or heading takes
/// pasted items without doubling their marker (`- - milk`): lines pasted at
/// its start come in place of its marker, or above it when they end with a
/// line break, and text pasted further in goes on with the line.
pub(crate) fn paste_items(doc: &Doc, key: FieldKey, range: Range<usize>, pasted: &str) -> Option<Change> {
    let joining = joining(doc, key, pasted)?;
    let target = doc.line(key.block)?;
    if !range.is_empty() {
        let without = super::delete(doc, key, range);
        let Caret::Field(key, at) = without.caret else { return None };
        let without = Doc::parse(&without.text);
        return paste_items(&without, key, at..at, pasted).or_else(|| Some(super::paste(&without, key, at..at, pasted)));
    }
    if range.start > 0 || !pasted.contains('\n') {
        return Some(super::paste(doc, key, range, joining));
    }
    if target.style == LineStyle::default() {
        return None;
    }
    let line = doc.blocks.get(key.block)?.range.clone();
    let pasted = lines::with_newlines(pasted, doc.newline);
    // Under an indented item, the pasted ones are too.
    let indent = if target.style.list.is_some() { " ".repeat(target.style.indent) } else { String::new() };
    let mut new = String::with_capacity(pasted.len());
    for l in pasted.split_inclusive('\n') {
        if classify(l).kind.list().is_some() {
            new.push_str(&indent);
        }
        new.push_str(l);
    }
    let keep = if pasted.ends_with('\n') { line.start } else { target.content.start };
    let caret = line.start + new.len() + if pasted.ends_with('\n') { target.content.start - line.start } else { 0 };
    Some(Change { text: format!("{}{new}{}", &doc.src[..line.start], &doc.src[keep..]), caret: Caret::Source(caret) })
}

/// The note with `change` made to each of `fields` (in the note's order,
/// each with some of its visible characters). `change` gets a note holding
/// only the field's own line, or its table row under the table's header, so
/// a change to many lines costs what those lines do; it must leave the
/// number of lines and cells as it is.
pub(crate) fn on_fields(doc: &Doc, fields: &[(FieldKey, Range<usize>)], mut change: impl FnMut(&Doc, FieldKey, Range<usize>) -> Change) -> String {
    let row_of = |key: FieldKey| if doc.field_kind(key) == Some(FieldKind::Cell) { key.row } else { 0 };
    let mut edits = Vec::new();
    for group in fields.chunk_by(|a, b| (a.0.block, row_of(a.0)) == (b.0.block, row_of(b.0))) {
        let Some(part) = group.first().and_then(|(key, _)| Part::of(doc, key.block, row_of(*key))) else { continue };
        let mut alone = Doc::parse(&part.text);
        for (key, range) in group {
            let key = FieldKey { block: 0, row: if row_of(*key) == 0 { 0 } else { part.row }, col: key.col };
            let new = change(&alone, key, range.clone()).text;
            if new != alone.src {
                alone = Doc::parse(&new);
            }
        }
        // Only the part's own line may change, never the header around it.
        let tail = &part.text[part.own.end..];
        let own = alone.src.strip_prefix(&part.text[..part.own.start]).and_then(|s| s.strip_suffix(tail));
        if let Some(own) = own.filter(|own| *own != &part.text[part.own.clone()]) {
            edits.push(Edit { range: part.at, text: own.to_owned() });
        }
    }
    apply(&doc.src, &edits)
}

#[cfg(test)]
mod tests {
    use super::super::{set_mark, BOLD};
    use super::*;

    fn spot(block: usize, at: usize) -> Spot {
        Spot::new(FieldKey::body(block), at)
    }

    fn cell(block: usize, row: usize, col: usize) -> Spot {
        Spot::new(FieldKey { block, row, col }, 0)
    }

    /// Delete from `a` to `b`, whichever way it was selected; the new note
    /// with `|` where the caret goes.
    fn deleted(text: &str, a: Spot, b: Spot) -> String {
        let doc = Doc::parse(text);
        let change = delete_span(&doc, &Span::new(a, b));
        assert_eq!(change.text, delete_span(&doc, &Span::new(b, a)).text);
        let Caret::Field(key, at) = change.caret else { panic!("a caret in a field") };
        let new = Doc::parse(&change.text);
        assert!(new.field_kind(key).is_some() && at <= new.rich(key).len(), "{key:?} {at} in {:?}", change.text);
        let at = new.offset(key, at);
        format!("{}|{}", &change.text[..at], &change.text[at..])
    }

    fn copied(text: &str, a: Spot, b: Spot) -> String {
        copy_span(&Doc::parse(text), &Span::new(a, b))
    }

    #[test]
    fn deleting_across_lines_joins_what_is_left() {
        assert_eq!(deleted("- milk\n- eggs\n- bread", spot(0, 2), spot(2, 3)), "- mi|ad");
        // From the start of one item to the start of another: the last one stays as it is.
        assert_eq!(deleted("# Shop\n- [x] milk\n- [ ] eggs", spot(0, 0), spot(2, 0)), "- [ ] |eggs");
        assert_eq!(deleted("- milk\n- eggs\n\nlater", spot(0, 0), spot(1, 4)), "- |\n\nlater");
        assert_eq!(deleted("one\n\ntwo", spot(0, 3), spot(2, 0)), "one|two");
        // Styles cut through stay styles.
        assert_eq!(deleted("a **bold**\nand *it*", spot(0, 4), spot(1, 5)), "a **bo|**_t_");
        assert_eq!(deleted("a **bold**\n**bolder** z", spot(0, 4), spot(1, 4)), "a **bo|er** z");
        // The whole note.
        assert_eq!(deleted("# a\n- b\n", spot(0, 0), spot(2, 0)), "|");
        // Windows line endings stay.
        assert_eq!(deleted("a\r\nbcd\r\nefg\r\nh", spot(1, 1), spot(2, 1)), "a\r\nb|fg\r\nh");
    }

    #[test]
    fn deleting_numbered_items_keeps_the_count() {
        assert_eq!(deleted("1. a\n2. b\n3. c\n4. d", spot(1, 0), spot(3, 0)), "1. a\n2. |d");
        assert_eq!(deleted("1. a\n2. b\n3. c\n4. d", spot(0, 0), spot(2, 0)), "1. |c\n2. d");
        assert_eq!(deleted("1. a\n2. bb\n3. cc\n4. d", spot(1, 1), spot(2, 1)), "1. a\n2. b|c\n3. d");
    }

    #[test]
    fn blocks_inside_a_selection_go_as_a_whole() {
        let text = "one\n---\n| a | b |\n| --- | --- |\n| c | d |\ntwo";
        assert_eq!(deleted(text, spot(0, 1), spot(3, 1)), "o|wo");
        // Ending in the table takes all of it.
        assert_eq!(deleted(text, spot(0, 1), cell(2, 1, 0)), "o|\ntwo");
        assert_eq!(deleted(text, spot(1, 0), spot(3, 1)), "one\n|wo");
        assert_eq!(deleted(text, spot(1, 0), cell(2, 0, 0)), "one\n|\ntwo");
    }

    #[test]
    fn code_keeps_the_lines_outside_the_selection() {
        let text = "intro\n```rust\nlet a;\nlet b;\n```\nend";
        assert_eq!(deleted(text, spot(0, 5), spot(1, 7)), "intro|\n```rust\nlet b;\n```\nend");
        assert_eq!(deleted(text, spot(1, 6), spot(2, 1)), "intro\n```rust\nlet a;|\n```\nnd");
        assert_eq!(deleted(text, spot(0, 2), spot(1, 13)), "in|\nend");
        assert_eq!(deleted(text, spot(1, 0), spot(2, 3)), "intro\n|");
        assert_eq!(copied(text, spot(0, 5), spot(1, 6)), "\n```rust\nlet a;\n```");
        assert_eq!(copied(text, spot(0, 5), spot(1, 7)), "\n```rust\nlet a;\n```");
        assert_eq!(copied(text, spot(1, 7), spot(2, 3)), "```rust\nlet b;\n```\nend");
        // In a nested list item.
        let text = "- a\n  - b\n    ```\n    x\n    y\n    ```\nend";
        assert_eq!(deleted(text, spot(2, 5), spot(3, 1)), "- a\n  - b\n    ```\n    x|\n    ```\nnd");
        assert_eq!(copied(text, spot(2, 6), spot(3, 1)), "    ```\n    y\n    ```\ne");
    }

    #[test]
    fn cells_are_emptied_and_copied_as_a_rectangle() {
        let text = "| a | b | c |\n| --- | --- | --- |\n| d | **e** | f |\n| g | h | i |";
        assert_eq!(deleted(text, cell(0, 1, 1), cell(0, 2, 0)), "| a | b | c |\n| --- | --- | --- |\n| | |  | f |\n|  |  | i |");
        assert_eq!(copied(text, cell(0, 0, 1), cell(0, 1, 2)), "b\tc\n**e**\tf");
        assert_eq!(copied(text, cell(0, 0, 0), cell(0, 2, 2)), text);
        // All of a table that is all there is: still only its cells, unless
        // the whole note was chosen.
        let mut end = cell(0, 2, 2);
        end.at = 1;
        assert_eq!(deleted(text, cell(0, 0, 0), end), "| | |  |  |\n| --- | --- | --- |\n|  |  |  |\n|  |  |  |");
        let doc = Doc::parse(text);
        assert_eq!(delete_span(&doc, &Span::whole(&doc)).text, "");
        // With their pictures without a description, which other lines keep
        // at the ends of what is deleted.
        let text = "a![](a.png) b\n![](b.png)\nc![](c.png) d";
        assert_eq!(deleted(text, spot(0, 1), spot(2, 1)), "a|![](a.png)![](c.png) d");
        let text = "a![](a.png) b\nc![](c.png)\n---\nd";
        assert_eq!(deleted(text, spot(0, 1), spot(1, 1)), "a|![](a.png)\n---\nd");
        assert_eq!(deleted(text, spot(1, 0), spot(3, 0)), "a![](a.png) b\n|d");
        assert_eq!(deleted("ab![](a.png)\n---\nd", spot(0, 1), spot(1, 1)), "a|\nd");
        assert_eq!(deleted("[a](https://x.test) **b** ``a`c``\n---\nd", spot(0, 6), spot(1, 1)), "[a](https://x.test) **b** a\\`|\nd");
        assert_eq!(deleted("ab\n- **c** *d*", spot(0, 0), spot(1, 1)), "- |*d*");
        let text = "| ![](a.png) | ![](b.png) c | d |\n| --- | --- | --- |";
        assert_eq!(copied(text, cell(0, 0, 0), cell(0, 0, 1)), "![](a.png)\t![](b.png) c");
    }

    #[test]
    fn copying_lines_gives_their_markdown() {
        let text = "# Plan\n- [x] one *two*\n  - three\\*\n\nend of it";
        assert_eq!(copied(text, spot(0, 0), spot(4, 9)), text);
        assert_eq!(copied(text, spot(1, 0), spot(3, 0)), "- [x] one *two*\n  - three\\*\n");
        assert_eq!(copied(text, spot(1, 4), spot(2, 2)), "*two*\n  - th");
        assert_eq!(copied(text, spot(1, 4), spot(2, 0)), "*two*\n");
    }

    #[test]
    fn pasted_items_dont_double_their_markers() {
        let pasted = |text: &str, at: (usize, usize, usize), clip: &str| {
            let doc = Doc::parse(text);
            let key = FieldKey::body(at.0);
            let change = paste_items(&doc, key, at.1..at.2, clip).unwrap_or_else(|| super::super::paste(&doc, key, at.1..at.2, clip));
            let Caret::Source(at) = change.caret else { panic!("a place in the note") };
            format!("{}|{}", &change.text[..at], &change.text[at..])
        };
        assert_eq!(pasted("- a\n- ", (1, 0, 0), "- b\n- [ ] c"), "- a\n- b\n- [ ] c|");
        assert_eq!(pasted("- a\n  - ", (1, 0, 0), "- b\n- c"), "- a\n  - b\n  - c|");
        assert_eq!(pasted("- [ ] ", (0, 0, 0), "- b"), "- [ ] b|");
        assert_eq!(pasted("- ad", (0, 1, 1), "- b\n- c"), "- ab\n- c|d");
        assert_eq!(pasted("- eggs", (0, 0, 0), "- milk\n"), "- milk\n- |eggs");
        assert_eq!(pasted("- eggs", (0, 0, 4), "- milk\n- tea"), "- milk\n- tea|");
        // Into plain text or an empty line as it is; one "- " there is text.
        assert_eq!(pasted("", (0, 0, 0), "- b\n- c"), "- b\n- c|");
        assert_eq!(pasted("a ", (0, 2, 2), "- b"), "a - b|");
        assert_eq!(pasted("a ", (0, 2, 2), "- b\n- c"), "a b\n- c|");
    }

    #[test]
    fn a_style_goes_on_every_line_and_cell() {
        let text = "one\n- two\n\n| a | b |\n| --- | --- |\n| c | d\\|e |\n```\ncode\n```\nend";
        let doc = Doc::parse(text);
        let span = Span::new(spot(0, 1), spot(5, 2));
        let fields: Vec<_> = span.fields(&doc).into_iter().filter(|(k, _)| doc.field_kind(*k) != Some(FieldKind::Literal)).collect();
        let bold = on_fields(&doc, &fields, |d, k, r| set_mark(d, k, r, BOLD, true));
        assert_eq!(
            bold,
            "o**ne**\n- **two**\n\n| **a** | **b** |\n| --- | --- |\n| **c** | **d\\|e** |\n```\ncode\n```\n**en**d"
        );
        let doc = Doc::parse(&bold);
        assert_eq!(on_fields(&doc, &fields, |d, k, r| set_mark(d, k, r, BOLD, false)), text);
    }

    /// What a note shows, block by block.
    fn shown(doc: &Doc) -> Vec<String> {
        let whole = Span::whole(doc);
        let fields = whole.fields(doc);
        (0..doc.blocks.len())
            .map(|b| {
                let text: Vec<_> = fields.iter().filter(|(k, _)| k.block == b).map(|(k, _)| doc.rich(*k).content.text).collect();
                format!("{:?} {}", std::mem::discriminant(&doc.blocks[b].kind), text.join("|"))
            })
            .collect()
    }

    /// Every selection there is in a few notes: only what it covers goes,
    /// and what a copy of it holds is what it covers.
    #[test]
    fn any_selection_takes_exactly_what_it_covers() {
        for text in [
            "# He*ad* #\n1. a **b*c*** `d`\n2) [t](u) \\*x\n\n> q\n---\n- [x] [[W|w]]\n",
            "a\n```rs\nx\n\ny\n```\n  - **b**\n| h | i |\n| --- | --- |\n| *j* | k\\|l |\nz - 1. ~~s~~",
            "a\r\n- b\r\n~~~\r\nc\r\nd\r\n~~~\r\n![p](p.png)\r\ne  \r\n",
        ] {
            let doc = Doc::parse(text);
            let before = shown(&doc);
            let mut spots = Vec::new();
            for block in 0..doc.blocks.len() {
                let keys: Vec<_> = Span::whole(&doc).fields(&doc).into_iter().filter(|(k, _)| k.block == block).collect();
                if keys.is_empty() {
                    spots.push(spot(block, 0));
                }
                for (key, r) in keys {
                    let t = doc.rich(key).content.text;
                    let split = |at: &usize| t.chars().nth(*at) == Some('\n') && *at > 0 && t.chars().nth(at - 1) == Some('\r');
                    spots.extend((0..=r.end).filter(|at| !split(at)).map(|at| Spot::new(key, at)));
                }
            }
            for (i, &a) in spots.iter().enumerate() {
                for &b in &spots[i + 1..] {
                    if a.key == b.key {
                        continue;
                    }
                    let what = format!("{a:?} to {b:?} of {text:?}");
                    deleted(text, a, b);
                    let span = Span::new(a, b);
                    let new = delete_span(&doc, &span).text;
                    let after = shown(&Doc::parse(&new));
                    if span.is_whole(&doc) || span.cells().is_some() {
                        continue;
                    }
                    let (first, last) = (a.key.block, b.key.block);
                    assert_eq!(after[..first], before[..first], "above {what}: {new:?}");
                    let below = before.len() - last - 1;
                    assert_eq!(after[after.len() - below..], before[last + 1..], "below {what}: {new:?}");
                    let part = |s: Spot, r: Range<usize>| if doc.field_kind(s.key) == Some(FieldKind::Cell) { String::new() } else { doc.rich(s.key).content.slice(r).text };
                    let want = part(a, 0..a.at) + &part(b, b.at..usize::MAX);
                    let got: String = after[first..after.len() - below].iter().map(|s| s.split_once(' ').unwrap().1).collect();
                    // (Markdown doesn't show spaces at a line's start.)
                    let plain = |s: &str| s.replace(['\r', '\n', ' '], "");
                    assert_eq!(plain(&got), plain(&want), "{what}: {new:?}");
                    // Copied, it holds the same characters it takes out.
                    let copy = shown(&Doc::parse(&copy_span(&doc, &span)));
                    let copy: String = copy.iter().map(|s| s.split_once(' ').unwrap().1).collect();
                    let covered: String = span.fields(&doc).into_iter().map(|(k, r)| doc.rich(k).content.slice(r).text).collect::<Vec<_>>().join("|");
                    let plain = |s: &str| s.replace(['\r', '\n', ' ', '|'], "");
                    assert_eq!(plain(&copy), plain(&covered), "copy of {what}");
                }
            }
        }
    }

    #[test]
    fn the_source_range_takes_in_markers_of_whole_lines() {
        let doc = Doc::parse("# a\n- bc\n---\n| x |\n| --- |\n");
        let source = |a, b| doc.src[Span::new(a, b).source(&doc)].to_owned();
        assert_eq!(source(spot(0, 0), spot(1, 1)), "# a\n- b");
        assert_eq!(source(spot(0, 1), spot(1, 0)), "\n");
        assert_eq!(source(spot(1, 1), spot(2, 0)), "c\n---");
        assert_eq!(source(spot(2, 0), cell(3, 0, 0)), "---\n| x |\n| --- |");
    }
}
