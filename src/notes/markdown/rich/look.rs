//! How text looks, as commands take it away or hand it on: Clear formatting,
//! and the format painter, which picks a look up in one place and gives it
//! to others. Both editors use these, source editing by reading the text as
//! the reader sees it, so a selection means the same in either.
use super::super::commands::{byte_range, format_lines, selection_after, Lines};
use super::*;

/// Formatting picked up from text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    /// Its text styles.
    marks: u8,
    /// Its line's heading level and list, when picked up with no selection
    /// or with whole lines.
    line: Option<(u8, Option<List>)>,
}

impl Look {
    /// The look with these text styles instead.
    pub(crate) fn with_marks(self, marks: u8) -> Look {
        Look { marks, ..self }
    }
}

/// What a command does to the formatting of the text selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Restyle {
    /// Take the text styles away and, if asked to, headings, lists and links.
    Clear { headings: bool, lists: bool, links: bool },
    /// Give it a look picked up elsewhere (`lines`: with its heading or list).
    Paint { look: Look, lines: bool },
}

impl Restyle {
    /// The styles text gets, also what is typed at a caret it is used at.
    pub(crate) fn marks(self) -> u8 {
        match self {
            Restyle::Clear { .. } => 0,
            Restyle::Paint { look, .. } => look.marks,
        }
    }

    /// Change one field's characters.
    pub(crate) fn field(self, doc: &Doc, key: FieldKey, range: Range<usize>) -> Change {
        set_marks(doc, key, range, self.marks(), matches!(self, Restyle::Clear { links: true, .. }))
    }

    /// The change to the lines themselves. `whole`: all of each is selected.
    pub(crate) fn lines(self, whole: bool) -> Option<Lines> {
        match self {
            Restyle::Clear { headings, lists, .. } => {
                (headings || lists).then_some(Lines::Style { heading: headings.then_some(0), list: lists.then_some(None) })
            }
            // Body text painted on part of a line changes only that part.
            Restyle::Paint { look, lines } => {
                look.line.filter(|&line| lines && (whole || line != (0, None))).map(|(heading, list)| Lines::Style { heading: Some(heading), list: Some(list) })
            }
        }
    }
}

/// The text a command changes the look of.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    /// The lines and cells, each with some of its visible characters.
    pub fields: Vec<(FieldKey, Range<usize>)>,
    /// Whole lines are selected.
    pub whole: bool,
}

impl Target {
    /// What is selected from one end of `span` to the other, but nothing of
    /// code. With both at one place it is the word around it, with
    /// `touching` also one that ends or starts there.
    pub(crate) fn of(doc: &Doc, span: &Span, touching: bool) -> Self {
        let (start, end) = span.ends();
        let key = start.key;
        if key != end.key {
            let mut fields = span.fields(doc);
            fields.retain(|(key, _)| has_styles(doc, *key));
            return Self { fields, whole: true };
        }
        if !has_styles(doc, key) {
            return Self::default();
        }
        let content = doc.rich(key).content;
        if start.at == end.at {
            let word = word_at(&content.text, start.at).filter(|w| touching || w.start < start.at && start.at < w.end);
            return Self { fields: word.map(|w| (key, w)).into_iter().collect(), whole: false };
        }
        Self { fields: vec![(key, start.at..end.at)], whole: start.at == 0 && end.at >= content.len() }
    }
}

fn has_styles(doc: &Doc, key: FieldKey) -> bool {
    matches!(doc.field_kind(key), Some(FieldKind::Line | FieldKind::Cell))
}

/// The word at caret position `at`, also just before or after it.
fn word_at(text: &str, at: usize) -> Option<Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let word = |i: &usize| chars.get(*i).is_some_and(|c| c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}' | '_'));
    let start = (0..at).rev().take_while(word).last().unwrap_or(at);
    let end = (at..chars.len()).take_while(word).last().map_or(at, |i| i + 1);
    (start < end).then_some(start..end)
}

/// The look of what is selected from one end of `span` to the other (its
/// first characters'), or of the text at a caret. `None` in code.
pub(crate) fn pick(doc: &Doc, span: &Span) -> Option<Look> {
    let (start, end) = span.ends();
    let target = Target::of(doc, span, false);
    let marks = |key: FieldKey, r: Range<usize>| {
        let content = doc.rich(key).content;
        let at = r.clone().zip(content.text.chars().skip(r.start)).find(|(_, c)| !c.is_whitespace())?.0;
        content.attr.get(at).map(|a| a.marks)
    };
    let line = |key: FieldKey| doc.line(key.block).map(|p| (p.style.heading, p.style.list));
    if start == end {
        if !has_styles(doc, start.key) {
            return None;
        }
        // The character before the caret, whose style typing goes on in.
        let content = doc.rich(start.key).content;
        let at = content.attr.get(start.at.saturating_sub(1));
        return Some(Look { marks: at.map_or(0, |a| a.marks), line: line(start.key) });
    }
    let (key, marks) = target.fields.iter().find_map(|(key, r)| Some((*key, marks(*key, r.clone())?)))?;
    Some(Look { marks, line: line(key).filter(|_| target.whole) })
}

/// Give visible characters `range` exactly the text styles `marks`; `unlink`
/// takes their links away too, but never a picture.
fn set_marks(doc: &Doc, key: FieldKey, range: Range<usize>, marks: u8, unlink: bool) -> Change {
    let rich = doc.rich(key);
    let range = range.start.min(rich.len())..range.end.min(rich.len());
    let mut want = rich.content.clone();
    for a in &mut want.attr[range.clone()] {
        a.marks = marks;
        if unlink && !matches!(a.link.as_deref(), Some(Link::Image(_) | Link::Bare)) {
            a.link = None;
            a.link_at = 0;
        }
    }
    let want = want.normalized();
    // Text without markup needs no escapes either.
    let cands = if want.styled() { Vec::new() } else { vec![want.text.clone()] };
    Change { text: write_field(doc, key, &want, &rich.empties(&(0..0), 0), cands, Unwritable::Keep), caret: Caret::Field(key, range.end) }
}

/// The ends of source characters `selection`, as the reader sees them.
fn source_span(doc: &Doc, selection: &Range<usize>) -> Span {
    let r = byte_range(&doc.src, selection.clone());
    let spot = |at: usize| match doc.locate(at) {
        Caret::Field(key, at) => Spot::new(key, at),
        Caret::Block(b) => Spot::new(FieldKey::body(b), 0),
        Caret::Source(_) => Spot::new(FieldKey::body(0), 0),
    };
    Span::new(spot(r.start), spot(r.end))
}

/// [`pick`] in a source editor.
pub(crate) fn pick_source(text: &str, selection: &Range<usize>) -> Option<Look> {
    let doc = Doc::parse(text);
    pick(&doc, &source_span(&doc, selection))
}

/// Restyle source characters `selection` (`touching` as for [`Target::of`]);
/// the selection to leave, or `None` with nothing there to restyle.
pub(crate) fn restyle_source(text: &mut String, selection: Range<usize>, how: Restyle, touching: bool) -> Option<Range<usize>> {
    let doc = Doc::parse(text);
    let span = source_span(&doc, &selection);
    let target = Target::of(&doc, &span, touching);
    let new = on_fields(&doc, &target.fields, |doc, key, range| how.field(doc, key, range));
    let mut selection = selection;
    if new != *text {
        *text = new;
        let doc = Doc::parse(text);
        // Around the characters selected, not what marks them.
        let at = |s: Spot, chars: Option<Range<usize>>| match (doc.field_kind(s.key), chars) {
            (None, _) => doc.blocks.get(s.key.block).map_or(0..0, |b| b.range.clone()),
            (_, Some(r)) if r.end <= doc.rich(s.key).len() => {
                let r = doc.rich(s.key).span(&r);
                doc.source_offset(s.key, r.start)..doc.source_offset(s.key, r.end)
            }
            _ => doc.offset(s.key, s.at)..doc.offset(s.key, s.at),
        };
        let (start, end) = span.ends();
        let some = |r: Range<usize>| Some(r).filter(|_| start != end);
        let from = at(start, some(start.at..start.at + 1)).start;
        let to = at(end, end.at.checked_sub(1).and_then(|before| some(before..end.at))).end;
        selection = selection_after(text, from..to.max(from));
    }
    let on_lines = span.cells().is_none() || doc.line(span.head.key.block).is_some();
    match how.lines(target.whole).filter(|_| on_lines) {
        Some(op) => Some(format_lines(text, selection, op)),
        None => Some(selection).filter(|_| !target.fields.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: Restyle = Restyle::Clear { headings: true, lists: true, links: true };
    const TEXT: Restyle = Restyle::Clear { headings: false, lists: false, links: false };

    /// The source and selection between the two `¦` (or at the one) in `text`.
    fn marked(text: &str) -> (String, Range<usize>) {
        let ends: Vec<usize> = text.chars().enumerate().filter(|(_, c)| *c == '¦').map(|(i, _)| i).collect();
        let start = ends[0];
        (text.replace('¦', ""), start..ends.get(1).map_or(start, |e| e - 1))
    }

    fn with_marks(text: &str, sel: Range<usize>) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        chars.insert(sel.end, '¦');
        if !sel.is_empty() {
            chars.insert(sel.start, '¦');
        }
        chars.into_iter().collect()
    }

    fn restyled(text: &str, how: Restyle) -> String {
        let (mut text, sel) = marked(text);
        let new = restyle_source(&mut text, sel.clone(), how, false);
        with_marks(&text, new.unwrap_or(sel))
    }

    #[test]
    fn source_is_cleared_as_the_reader_sees_it() {
        assert_eq!(restyled("a **b ¦c** d¦", TEXT), "a **b** ¦c d¦");
        assert_eq!(restyled("a **b¦c** d", TEXT), "a b¦c d");
        assert_eq!(restyled("a **bc¦** d", TEXT), "a **bc¦** d");
        assert_eq!(restyled("¦## **T**\n- *a*¦", ALL), "¦T\na¦");
        assert_eq!(restyled("## [¦a](b) c¦\r\n1. *d*", ALL), "¦a c¦\r\n1. *d*");
        assert_eq!(restyled("¦- [x] # *a*\r\n\r\n> b\r\n¦", TEXT), "- [x] # ¦a\r\n\r\n> b\r\n¦");
        for code in ["```\n¦**a**¦\n```", "¦```\n# a\n- b\n```\n¦", "```\n# a¦\n```", "```\n¦# a¦\n```", "```\n¦# a\n\n- b¦\n```"] {
            assert_eq!(restyled(code, TEXT), code);
            assert_eq!(restyled(code, ALL), code);
        }
        // What only a marker kept from being one stays text.
        assert_eq!(restyled("## 1. Pl¦an", ALL), "1\\. Pl¦an");
        assert_eq!(restyled("> - a¦\r\nb", ALL), "\\- a¦\r\nb");
        assert_eq!(restyled("¦## Title ##¦\r\nb", ALL), "¦Title¦\r\nb");
        assert_eq!(restyled("¦## ---\n# -5 x¦", ALL), "¦\\---\n-5 x¦");
        assert_eq!(restyled("- # 1. a¦", Restyle::Clear { headings: true, lists: false, links: false }), "- 1. a¦");
        // Pictures and what only looks like markup stay.
        assert_eq!(restyled("¦x ![**p**](q.png) \\*y\\* 2 * 3 **z**¦", ALL), "¦x ![**p**](q.png) \\*y\\* 2 \\* 3 z¦");
        assert_eq!(restyled("| **¦a** | *b*¦ |\n| --- | --- |", ALL), "| ¦a | b¦ |\n| --- | --- |");
    }

    #[test]
    fn a_look_goes_from_line_to_line() {
        let paint = |from: &str, to: &str, lines: bool| {
            let (text, sel) = marked(from);
            restyled(to, Restyle::Paint { look: pick_source(&text, &sel).expect("a look"), lines })
        };
        // Part of a line gives only its text styles.
        assert_eq!(paint("# a **¦b¦**", "¦c d¦", true), "**¦c d¦**");
        assert_eq!(paint("# **a¦**", "c ¦d¦", true), "# c **¦d¦**");
        assert_eq!(paint("# **a¦**", "c ¦d¦", false), "c **¦d¦**");
        assert_eq!(paint("a¦", "- **¦c¦** d", true), "- ¦c¦ d", "a plain line leaves part of an item in its list");
        assert_eq!(paint("a¦", "¦- **c**¦", true), "¦c¦");
        // Numbers go on from the item above.
        assert_eq!(paint("1. a¦", "3. x\n¦b\n\n- c¦", true), "3. x\n4. ¦b\n\n5. c¦");
        assert_eq!(paint("- [x] a¦", "- [x] b¦\n", true), "- [x] b¦\n");
        // An empty line starts the heading or list, code never does.
        assert_eq!(paint("- a¦", "b\n¦", true), "b\n- ¦");
        assert_eq!(paint("# a¦", "¦\n```\nb\n```¦", true).replace('¦', ""), "# \n```\nb\n```");
        assert_eq!(pick_source("```\nab\n```", &(5..5)), None);
        assert_eq!(pick_source("  ", &(0..2)), None);
    }

    #[test]
    fn any_restyle_reads_back() {
        let pieces = ["a", " ", "**", "*", "`", "~~", "==", "[x](y)", "![p](q)", "\\", "\n", "# ", "- ", "1. ", "> ", "| ", "é", "https://a.b "];
        let mut seed = 7u32;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) as usize % n
        };
        for _ in 0..4000 {
            let text: String = (0..next(14) + 1).map(|_| pieces[next(pieces.len())]).collect();
            let n = text.chars().count();
            let (a, b) = (next(n + 1), next(n + 1));
            let sel = a.min(b)..a.max(b);
            let marks = next(32) as u8;
            let look = Look { marks, line: Some((next(7) as u8, [None, Some(List::Number), Some(List::Task)][next(3)])) };
            for how in [ALL, TEXT, Restyle::Paint { look, lines: false }, Restyle::Paint { look, lines: true }] {
                let mut new = text.clone();
                let after = restyle_source(&mut new, sel.clone(), how, true).unwrap_or(sel.clone());
                assert!(after.start <= after.end && after.end <= new.chars().count(), "{text:?} {sel:?} {how:?}");
                let shown = |s: &str| {
                    let doc = Doc::parse(s);
                    doc.blocks.iter().enumerate().filter(|(_, b)| matches!(b.kind, Kind::Text(_))).map(|(i, _)| doc.rich(FieldKey::body(i)).content.text).collect::<String>()
                };
                if how == TEXT || how == (Restyle::Paint { look, lines: false }) {
                    assert_eq!(shown(&new), shown(&text), "{text:?} {sel:?} {how:?} gave {new:?}");
                }
            }
        }
    }
}
