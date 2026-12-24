//! Editing commands that work on any text, whatever its format: indenting,
//! comments, letter case, sorting, wrapping a selection, Enter that keeps
//! indentation, and web addresses under the pointer. Selections are char
//! ranges, as egui counts them; byte offsets are used only to splice.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::ops::Range;

use eframe::egui::{text::LayoutJob, FontId, TextFormat};

use super::markdown::commands::{byte_at, byte_range, selection_after, word_at};
use super::{
    markdown::{Paint, Style},
    syntax,
};

/// Text without markup: one style, with find matches marked.
pub(crate) fn literal(text: &str, style: Style, monospace: bool, found: &[Range<usize>], active: Option<usize>) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font = if monospace { FontId::monospace(style.size) } else { crate::theme::note(style.size) };
    let format = TextFormat { font_id: font, color: style.text, ..Default::default() };
    Paint::new(text, found, active, &style).append(&mut job, text, &format);
    if text.is_empty() {
        job.append("", 0.0, format);
    }
    job
}

/// A code file: like [`literal`], in the colours of its language where it is
/// `lit` (bytes).
pub(crate) fn code(text: &str, language: &syntax::Language, style: Style, found: &[Range<usize>], active: Option<usize>, lit: Range<usize>) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.text.reserve(text.len());
    let format = TextFormat { font_id: FontId::monospace(style.size), color: style.text, ..Default::default() };
    style.code.append(&mut job, &mut Paint::new(text, found, active, &style), text, Some(language), &format, lit);
    if text.is_empty() {
        job.append("", 0.0, format);
    }
    job
}

/// The whole lines a byte range touches, without the last line's newline. A
/// selection that ends at the start of a line leaves that line out.
pub(crate) fn line_span(text: &str, r: &Range<usize>) -> Range<usize> {
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let end = if !r.is_empty() && r.end > start && text[..r.end].ends_with('\n') {
        r.end - 1
    } else {
        text[r.end..].find('\n').map_or(text.len(), |n| r.end + n)
    };
    start..end.max(start)
}

/// The line ending text at byte `at` should use: its own line's, or on the
/// last line the one before. `None` in text of one line.
pub(crate) fn newline_at(text: &str, at: usize) -> Option<&'static str> {
    let lf = text[at..].find('\n').map(|n| at + n).or_else(|| text[..at].rfind('\n'))?;
    Some(if text[..lf].ends_with('\r') { "\r\n" } else { "\n" })
}

/// `text` with `newline` for every line ending in it.
pub(crate) fn with_newlines<'a>(text: &'a str, newline: &str) -> Cow<'a, str> {
    if !text.contains('\n') {
        return Cow::Borrowed(text);
    }
    let unix = text.replace("\r\n", "\n");
    Cow::Owned(if newline == "\n" { unix } else { unix.replace('\n', newline) })
}

/// One replacement, at a byte offset of the original text.
pub(crate) struct Edit {
    at: usize,
    old: usize,
    new: String,
    /// A caret exactly at `at` stays before the new text (an insertion after it).
    before: bool,
}

impl Edit {
    /// Replace `old` bytes at `at`; a caret inside them moves past the new text.
    pub(crate) fn replace(at: usize, old: usize, new: &str) -> Self {
        Self { at, old, new: new.to_owned(), before: false }
    }

    /// Insert before the text at `at`: a caret there moves past the insertion.
    pub(crate) fn insert(at: usize, new: &str) -> Self {
        Self::replace(at, 0, new)
    }

    /// Insert after a caret at `at`, which stays where it is.
    pub(crate) fn insert_after(at: usize, new: &str) -> Self {
        Self { at, old: 0, new: new.to_owned(), before: true }
    }
}

/// Apply edits (sorted, not overlapping) and carry the selection across them.
/// A selection that starts where text is inserted keeps starting there, so
/// lines selected from their start stay selected from their start.
pub(crate) fn apply(text: &mut String, r: Range<usize>, edits: Vec<Edit>) -> Range<usize> {
    let map = |p: usize, start: bool| {
        let mut delta = 0isize;
        for e in &edits {
            if p < e.at || (p == e.at && (e.before || (start && e.old == 0))) {
                break;
            }
            if p <= e.at + e.old {
                return (e.at + e.new.len()).saturating_add_signed(delta);
            }
            delta += e.new.len() as isize - e.old as isize;
        }
        p.saturating_add_signed(delta)
    };
    let moved = map(r.start, !r.is_empty())..map(r.end, false);
    // Written out once, however many edits there are.
    let mut out = String::with_capacity(text.len() + edits.iter().map(|e| e.new.len()).sum::<usize>());
    let mut at = 0;
    for e in &edits {
        out.push_str(&text[at..e.at]);
        out.push_str(&e.new);
        at = e.at + e.old;
    }
    out.push_str(&text[at..]);
    *text = out;
    selection_after(text, moved)
}

/// The lines of `span` with their byte offsets; a line keeps a final `\r`.
fn lines_in(text: &str, span: Range<usize>) -> impl Iterator<Item = (usize, &str)> {
    let mut at = span.start;
    text[span].split('\n').map(move |line| {
        let start = at;
        at += line.len() + 1;
        (start, line)
    })
}

fn leading_ws(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Indent every non-blank line the selection touches by `unit`.
pub(crate) fn indent(text: &mut String, selection: Range<usize>, unit: &str) -> Range<usize> {
    indent_where(text, selection, unit, |_, _| Some(0))
}

/// [`indent`] for some of the lines. `skip` gets where a line starts and the
/// line, and says how much of its start stays in front of the indentation;
/// `None` leaves the line alone.
pub(crate) fn indent_where(text: &mut String, selection: Range<usize>, unit: &str, skip: impl Fn(usize, &str) -> Option<usize>) -> Range<usize> {
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    let edits = lines_in(text, span)
        .filter_map(|(at, line)| {
            let skip = skip(at, line)?;
            (!blank(&line[skip..])).then(|| Edit { at: at + skip, old: 0, new: unit.to_owned(), before: false })
        })
        .collect();
    apply(text, r, edits)
}

/// Take one level of indentation off every line the selection touches: a
/// tab, or up to as many spaces as `unit` is wide.
pub(crate) fn outdent(text: &mut String, selection: Range<usize>, unit: &str) -> Range<usize> {
    outdent_where(text, selection, unit, |_, _| Some(0))
}

/// [`outdent`] for some of the lines, as [`indent_where`] picks them.
pub(crate) fn outdent_where(text: &mut String, selection: Range<usize>, unit: &str, skip: impl Fn(usize, &str) -> Option<usize>) -> Range<usize> {
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    let width = if unit.starts_with('\t') { 4 } else { unit.len().max(1) };
    let edits = lines_in(text, span)
        .filter_map(|(at, line)| {
            let skip = skip(at, line)?;
            let line = &line[skip..];
            let old = if line.starts_with('\t') { 1 } else { line.bytes().take(width).take_while(|b| *b == b' ').count() };
            (old > 0).then(|| Edit { at: at + skip, old, new: String::new(), before: false })
        })
        .collect();
    apply(text, r, edits)
}

/// Tab: indent the lines of a selection that spans lines, otherwise type one
/// level of indentation in place of the selection.
pub(crate) fn tab(text: &mut String, selection: Range<usize>, unit: &str) -> Range<usize> {
    let r = byte_range(text, selection.clone());
    if text[r.clone()].contains('\n') {
        return indent(text, selection, unit);
    }
    text.replace_range(r.clone(), unit);
    let end = text[..r.start + unit.len()].chars().count();
    end..end
}

/// Comment the lines a selection touches in or out. `close` is empty for a
/// line comment. Comments line up at the least indented line, and lines that
/// are all comments are uncommented.
pub(crate) fn toggle_comment(text: &mut String, selection: Range<usize>, (open, close): (&str, &str)) -> Range<usize> {
    let r = byte_range(text, selection);
    let span = line_span(text, &r);
    let lines: Vec<(usize, &str)> = lines_in(text, span).collect();
    let content = |line: &str| line.trim_end_matches('\r').trim_end().len();
    let commented = |line: &str| {
        let body = &line[leading_ws(line)..content(line)];
        body.starts_with(open) && body.ends_with(close) && body.len() >= open.len() + close.len()
    };
    let filled: Vec<&(usize, &str)> = lines.iter().filter(|(_, l)| !blank(l)).collect();
    if filled.is_empty() {
        // Nothing to comment yet: start a comment at the caret.
        let (lead, trail) = (format!("{open} "), if close.is_empty() { String::new() } else { format!(" {close}") });
        let caret = r.start;
        text.insert_str(caret, &format!("{lead}{trail}"));
        let at = text[..caret + lead.len()].chars().count();
        return at..at;
    }
    let mut edits = Vec::new();
    if filled.iter().all(|(_, l)| commented(l)) {
        for &&(at, line) in &filled {
            let start = leading_ws(line);
            let end = content(line);
            let after_open = start + open.len();
            let old_open = open.len() + usize::from(line[after_open..].starts_with(' ') && after_open < end - close.len());
            edits.push(Edit { at: at + start, old: old_open, new: String::new(), before: false });
            if !close.is_empty() {
                let close_at = end - close.len();
                let space = usize::from(line[..close_at].ends_with(' ') && close_at > start + old_open);
                edits.push(Edit { at: at + close_at - space, old: close.len() + space, new: String::new(), before: true });
            }
        }
    } else {
        let column = filled.iter().map(|(_, l)| leading_ws(l)).min().unwrap_or(0);
        for &&(at, line) in &filled {
            edits.push(Edit { at: at + column, old: 0, new: format!("{open} "), before: false });
            if !close.is_empty() {
                edits.push(Edit { at: at + content(line), old: 0, new: format!(" {close}"), before: true });
            }
        }
    }
    apply(text, r, edits)
}

/// Wrap the selection (or the word at the caret) in `open` and `close`, or
/// unwrap it when it already is. The selection keeps the inner text.
pub(crate) fn toggle_wrap(text: &mut String, selection: Range<usize>, open: &str, close: &str) -> Range<usize> {
    let mut r = byte_range(text, selection);
    if r.is_empty() {
        if let Some(word) = word_at(text, r.start) {
            r = word;
        }
    }
    if text[..r.start].ends_with(open) && text[r.end..].starts_with(close) {
        text.replace_range(r.end..r.end + close.len(), "");
        text.replace_range(r.start - open.len()..r.start, "");
        return selection_after(text, r.start - open.len()..r.end - open.len());
    }
    let inner = &text[r.clone()];
    if inner.len() >= open.len() + close.len() && inner.starts_with(open) && inner.ends_with(close) {
        text.replace_range(r.end - close.len()..r.end, "");
        text.replace_range(r.start..r.start + open.len(), "");
        return selection_after(text, r.start..r.end - open.len() - close.len());
    }
    text.insert_str(r.end, close);
    text.insert_str(r.start, open);
    selection_after(text, r.start + open.len()..r.end + open.len())
}

/// Letter case for [`change_case`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Case {
    Upper,
    Lower,
    Title,
}

impl Case {
    pub(crate) const ALL: [Case; 3] = [Case::Upper, Case::Lower, Case::Title];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Case::Upper => "UPPERCASE",
            Case::Lower => "lowercase",
            Case::Title => "Title Case",
        }
    }

    pub(crate) fn apply(self, s: &str) -> String {
        match self {
            Case::Upper => s.to_uppercase(),
            Case::Lower => s.to_lowercase(),
            Case::Title => {
                let mut out = String::with_capacity(s.len());
                let mut prev: Option<char> = None;
                for c in s.chars() {
                    let starts_word = prev.is_none_or(|p| p.is_whitespace() || matches!(p, '-' | '/' | '(' | '[' | '{' | '"' | '\u{201c}'));
                    if starts_word {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    prev = Some(c);
                }
                out
            }
        }
    }
}

/// Change the case of the selection, or of the word at the caret.
pub(crate) fn change_case(text: &mut String, selection: Range<usize>, case: Case) -> Range<usize> {
    let r = byte_range(text, selection.clone());
    let target = if r.is_empty() { word_at(text, r.start) } else { Some(r.clone()) };
    let Some(target) = target else { return selection };
    let changed = case.apply(&text[target.clone()]);
    let start = target.start;
    text.replace_range(target, &changed);
    let whole = selection_after(text, start..start + changed.len());
    if selection.is_empty() {
        // The caret stays where it was in the word.
        let at = selection.start.min(whole.end);
        at..at
    } else {
        whole
    }
}

/// Sort the selected lines, or the paragraph at the caret when nothing is
/// selected (a selection is never widened), in natural order
/// ("Week 2" before "Week 10"), ignoring letter case. Lines already in that
/// order are sorted the other way round. Line endings stay where they were.
pub(crate) fn sort_lines(text: &mut String, selection: Range<usize>) -> Range<usize> {
    let r = byte_range(text, selection);
    let mut span = line_span(text, &r);
    if r.is_empty() {
        span = paragraph(text, span);
    }
    let lines: Vec<&str> = text[span.clone()].split('\n').collect();
    if lines.len() < 2 {
        return selection_after(text, r);
    }
    let endings: Vec<bool> = lines.iter().map(|l| l.ends_with('\r')).collect();
    let mut sorted: Vec<&str> = lines.iter().map(|l| l.trim_end_matches('\r')).collect();
    let order = |a: &&str, b: &&str| natural_cmp(a, b).then_with(|| a.cmp(b));
    if sorted.is_sorted_by(|a, b| order(a, b) != Ordering::Greater) {
        sorted.sort_by(|a, b| order(b, a));
    } else {
        sorted.sort_by(order);
    }
    let mut out = String::with_capacity(span.len());
    for (i, line) in sorted.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
        if endings[i] {
            out.push('\r');
        }
    }
    // The last line's ending isn't selected, nor half of a Windows one.
    let selected = span.start..span.start + out.trim_end_matches('\r').len();
    text.replace_range(span, &out);
    selection_after(text, selected)
}

/// The run of non-blank lines around a line.
fn paragraph(text: &str, line: Range<usize>) -> Range<usize> {
    if blank(&text[line.clone()]) {
        return line;
    }
    let mut start = line.start;
    while start > 0 {
        let prev = text[..start - 1].rfind('\n').map_or(0, |n| n + 1);
        if blank(&text[prev..start - 1]) {
            break;
        }
        start = prev;
    }
    let mut end = line.end;
    while end < text.len() {
        let next_end = text[end + 1..].find('\n').map_or(text.len(), |n| end + 1 + n);
        if blank(&text[end + 1..next_end]) {
            break;
        }
        end = next_end;
    }
    start..end
}

/// Compare ignoring case, with runs of digits compared as numbers.
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(ca), Some(cb)) = (a.chars().next(), b.chars().next()) else {
            // The shorter string, a prefix of the other, comes first.
            return (!a.is_empty()).cmp(&!b.is_empty());
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let da = a.len() - a.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let db = b.len() - b.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let (na, nb) = (a[..da].trim_start_matches('0'), b[..db].trim_start_matches('0'));
            let by_value = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
            if by_value != Ordering::Equal {
                return by_value;
            }
            a = &a[da..];
            b = &b[db..];
            continue;
        }
        let by_letter = ca.to_lowercase().cmp(cb.to_lowercase());
        if by_letter != Ordering::Equal {
            return by_letter;
        }
        a = &a[ca.len_utf8()..];
        b = &b[cb.len_utf8()..];
    }
}

/// Enter: a new line, in place of any selection, with the indentation the
/// line starts with and in the line ending it already uses (`\r\n` in
/// Windows files). `None` when a plain newline does just that, so the text
/// field types it.
pub(crate) fn enter(text: &mut String, selection: Range<usize>, keep_indent: bool, before_edit: impl FnOnce(&str)) -> Option<Range<usize>> {
    let mut r = byte_range(text, selection);
    // Never split a "\r\n": an end between its halves leaves both.
    let splits = |at: usize| at > 0 && text[..at].ends_with('\r') && text[at..].starts_with('\n');
    if splits(r.start) {
        r.start -= 1;
    }
    if r.end > r.start && splits(r.end) {
        r.end -= 1;
    }
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let end = text[r.start..].find('\n').map_or(text.len(), |n| r.start + n);
    let line = &text[start..end];
    let crlf = line.ends_with('\r') || text[..start].ends_with("\r\n");
    let indent = if keep_indent { &line[..leading_ws(line).min(r.start - start)] } else { "" };
    if indent.is_empty() && !crlf {
        return None;
    }
    let insertion = format!("{}{indent}", if crlf { "\r\n" } else { "\n" });
    before_edit(text);
    text.replace_range(r.clone(), &insertion);
    let caret = text[..r.start + insertion.len()].chars().count();
    Some(caret..caret)
}

/// The web address under the caret, in text without link markup.
pub(crate) fn url_at(text: &str, cursor: usize) -> Option<String> {
    let pos = byte_at(text, cursor);
    let start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let line = text[start..].split('\n').next()?;
    let mut from = 0;
    while let Some(found) = ["https://", "http://"].iter().filter_map(|p| line[from..].find(p)).min() {
        let begin = from + found;
        let tail = &line[begin..];
        let len = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '{' | '}' | '|' | '\\'))
            .unwrap_or(tail.len());
        let mut url = tail[..len].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        for (open, close) in [('(', ')'), ('[', ']')] {
            while url.ends_with(close) && url.matches(close).count() > url.matches(open).count() {
                url = &url[..url.len() - 1];
            }
        }
        let range = start + begin..start + begin + url.len();
        if range.contains(&pos) && super::markdown::commands::is_web_url(url) {
            return Some(url.to_owned());
        }
        from = begin + len.max(1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &str) -> Range<usize> {
        0..s.chars().count()
    }

    #[test]
    fn indenting_skips_blank_lines_and_keeps_the_selection_on_its_lines() {
        let mut s = "a\n\n  b\r\nc".to_owned();
        let sel = indent(&mut s, all("a\n\n  b\r\nc"), "\t");
        assert_eq!(s, "\ta\n\n\t  b\r\n\tc");
        assert_eq!(sel, 0..s.chars().count());
        let sel = outdent(&mut s, sel, "\t");
        assert_eq!(s, "a\n\n  b\r\nc");
        outdent(&mut s, sel, "    ");
        assert_eq!(s, "a\n\nb\r\nc");
        // Tab types indentation in place of a one-line selection.
        let mut s = "x = 1".to_owned();
        assert_eq!(tab(&mut s, 0..0, "    "), 4..4);
        assert_eq!(s, "    x = 1");
    }

    #[test]
    fn comments_line_up_and_round_trip() {
        let original = "def f():\n    return 1\n\n  # note";
        let mut s = original.to_owned();
        let sel = toggle_comment(&mut s, all(original), ("#", ""));
        assert_eq!(s, "# def f():\n#     return 1\n\n#   # note");
        toggle_comment(&mut s, sel, ("#", ""));
        assert_eq!(s, original);
        let mut css = "a { }\r\nb { }".to_owned();
        let sel = toggle_comment(&mut css, 0..1, ("/*", "*/"));
        assert_eq!(css, "/* a { } */\r\nb { }");
        toggle_comment(&mut css, sel, ("/*", "*/"));
        assert_eq!(css, "a { }\r\nb { }");
        let mut empty = String::new();
        assert_eq!(toggle_comment(&mut empty, 0..0, ("%", "")), 2..2);
        assert_eq!(empty, "% ");
    }

    #[test]
    fn wrapping_toggles_and_keeps_unicode_selections() {
        let mut s = "é \u{1f9ea}".to_owned();
        let sel = toggle_wrap(&mut s, 2..3, "\\textbf{", "}");
        assert_eq!(s, "é \\textbf{\u{1f9ea}}");
        assert_eq!(sel, 10..11);
        assert_eq!(toggle_wrap(&mut s, sel, "\\textbf{", "}"), 2..3);
        assert_eq!(s, "é \u{1f9ea}");
        let mut word = "x squared".to_owned();
        toggle_wrap(&mut word, 0..0, "$", "$");
        assert_eq!(word, "$x$ squared");
    }

    #[test]
    fn case_changes_keep_the_caret_and_handle_expansions() {
        let mut s = "straße don't stop".to_owned();
        assert_eq!(change_case(&mut s, 2..2, Case::Upper), 2..2);
        assert_eq!(s, "STRASSE don't stop");
        let sel = change_case(&mut s, all("STRASSE don't stop"), Case::Title);
        assert_eq!(s, "Strasse Don't Stop");
        assert_eq!(sel, all(&s));
    }

    #[test]
    fn sorting_is_natural_reversible_and_keeps_line_endings() {
        let mut s = "Week 10\r\nweek 2\r\nWeek 1\r\n\r\nafter".to_owned();
        let sel = sort_lines(&mut s, 1..1);
        assert_eq!(s, "Week 1\r\nweek 2\r\nWeek 10\r\n\r\nafter");
        assert_eq!(sel, 0..23, "no half of a line ending");
        sort_lines(&mut s, sel);
        assert_eq!(s, "Week 10\r\nweek 2\r\nWeek 1\r\n\r\nafter");
        assert_eq!(natural_cmp("a2", "a10"), Ordering::Less);
        assert_eq!(natural_cmp("a", "ab"), Ordering::Less);
        assert_eq!(natural_cmp("B", "a"), Ordering::Greater);
        // A lone line has nothing to sort, and a selected one is never widened.
        let mut one = "only".to_owned();
        sort_lines(&mut one, 0..0);
        assert_eq!(one, "only");
        let mut code = "z\nb\na\n".to_owned();
        assert_eq!(sort_lines(&mut code, 2..4), 2..4);
        assert_eq!(code, "z\nb\na\n");
    }

    #[test]
    fn enter_keeps_indentation_and_windows_line_endings() {
        let mut s = "\tline\r\nnext".to_owned();
        let caret = enter(&mut s, 5..5, true, |_| {}).unwrap();
        assert_eq!(s, "\tline\r\n\t\r\nnext");
        assert_eq!(caret, 8..8);
        let mut plain = "a".to_owned();
        assert_eq!(enter(&mut plain, 1..1, true, |_| {}), None);
        // The caret between "\r" and "\n" never splits them.
        let mut s = "ab\r\ncd".to_owned();
        enter(&mut s, 3..3, true, |_| {}).unwrap();
        assert_eq!(s, "ab\r\n\r\ncd");
        // A selection is replaced by the document's own line ending.
        let mut s = "alpha\r\nbeta\r\n".to_owned();
        assert_eq!(enter(&mut s, 0..7, true, |_| {}), Some(2..2));
        assert_eq!(s, "\r\nbeta\r\n");
        let mut s = "alpha\r\nbeta\r\n".to_owned();
        enter(&mut s, 0..6, true, |_| {}).unwrap();
        assert_eq!(s, "\r\n\r\nbeta\r\n", "a selection ending inside \"\\r\\n\" keeps it whole");
        let mut s = "\tx = 1\r\ny".to_owned();
        enter(&mut s, 1..6, true, |_| {}).unwrap();
        assert_eq!(s, "\t\r\n\t\r\ny");
        let mut lf = "alpha\nbeta".to_owned();
        assert_eq!(enter(&mut lf, 0..5, true, |_| {}), None, "the text field replaces it with \"\\n\" itself");
    }

    #[test]
    fn web_addresses_are_found_without_trailing_punctuation_or_braces() {
        let s = "See https://example.test/a_(b). And \\url{https://ctan.org}";
        assert_eq!(url_at(s, 8).as_deref(), Some("https://example.test/a_(b)"));
        assert_eq!(url_at(s, s.chars().count() - 3).as_deref(), Some("https://ctan.org"));
        assert_eq!(url_at(s, 1), None);
    }
}
