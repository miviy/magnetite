//! Markdown mutations. egui selections count Unicode scalar values; convert
//! to byte offsets only at the boundary where we splice a String.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    classify, lists,
    rich::{escape_line_start, parse_line, Doc, Kind, LineStyle},
    Block, List, Structure,
};
use crate::notes::lines;

pub(crate) fn byte_at(text: &str, at: usize) -> usize {
    text.char_indices().nth(at).map_or(text.len(), |(i, _)| i)
}

pub(crate) fn byte_range(text: &str, selection: Range<usize>) -> Range<usize> {
    let start = byte_at(text, selection.start.min(selection.end));
    start..start + byte_at(&text[start..], selection.end.abs_diff(selection.start))
}

pub(crate) fn selection_after(text: &str, bytes: Range<usize>) -> Range<usize> {
    let start = text[..bytes.start].chars().count();
    start..start + text[bytes].chars().count()
}

// Expand on grapheme boundaries so formatting never separates a base letter
// from its accents or vowel signs.
pub(crate) fn word_at(text: &str, cursor: usize) -> Option<Range<usize>> {
    let from = text[..cursor].rfind('\n').map_or(0, |offset| offset + 1);
    let line = text[from..].split('\n').next()?;
    let mut word = None;
    for (offset, cluster) in line.grapheme_indices(true) {
        let at = from + offset;
        if cluster.chars().any(|c| c.is_alphanumeric() || c == '_') {
            word.get_or_insert(at);
        } else {
            if let Some(start) = word.take() {
                if (start..at).contains(&cursor) {
                    return Some(start..at);
                }
            }
            if at >= cursor {
                break;
            }
        }
    }
    word.filter(|start| (*start..from + line.len()).contains(&cursor))
        .map(|start| start..from + line.len())
}

fn encloses_style(before: &str, after: &str, marker: &str) -> bool {
    if !before.ends_with(marker) || !after.starts_with(marker) {
        return false;
    }
    if marker != "*" {
        return true;
    }
    let opening = before.len() - before.trim_end_matches('*').len();
    let closing = after.len() - after.trim_start_matches('*').len();
    opening.min(closing) % 2 == 1
}

pub(crate) fn toggle_inline(
    text: &mut String,
    selection: Range<usize>,
    marker: &str,
) -> Range<usize> {
    let mut r = byte_range(text, selection);
    if marker.is_empty() {
        return selection_after(text, r);
    }
    if r.is_empty() {
        if let Some(word) = word_at(text, r.start) {
            r = word;
        }
    }
    if text[r.clone()].contains('\n') {
        return toggle_inline_per_line(text, r, marker);
    }
    if encloses_style(&text[..r.start], &text[r.end..], marker) {
        text.replace_range(r.end..r.end + marker.len(), "");
        text.replace_range(r.start - marker.len()..r.start, "");
        return selection_after(text, r.start - marker.len()..r.end - marker.len());
    }
    if r.len() >= marker.len() * 2
        && text[r.clone()].starts_with(marker)
        && text[r.clone()].ends_with(marker)
        && (marker != "*" || {
            let selected = &text[r.clone()];
            let left = selected.len() - selected.trim_start_matches('*').len();
            let right = selected.len() - selected.trim_end_matches('*').len();
            left.min(right) % 2 == 1
        })
    {
        text.replace_range(r.end - marker.len()..r.end, "");
        text.replace_range(r.start..r.start + marker.len(), "");
        return selection_after(text, r.start..r.end - marker.len() * 2);
    }
    text.insert_str(r.end, marker);
    text.insert_str(r.start, marker);
    selection_after(text, r.start + marker.len()..r.end + marker.len())
}

/// `[label](url)` that reads back as exactly this label and destination:
/// brackets and backslashes in the label are escaped, and parentheses and
/// spaces in the destination are percent-encoded (an unmatched parenthesis
/// would otherwise end or swallow the destination).
pub(crate) fn link_markup(label: &str, url: &str) -> String {
    let mut out = String::with_capacity(label.len() + url.len() + 4);
    out.push('[');
    for c in label.chars() {
        if matches!(c, '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push_str("](");
    out.push_str(&link_dest(url));
    out.push(')');
    out
}

/// A web address as a link's destination: spaces and parentheses
/// percent-encoded, so `(` and `)` in it can't end the link early.
pub(crate) fn link_dest(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        match c {
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            ' ' => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

/// Inline styles cannot span lines in either view, so a multi-line selection
/// is formatted line by line: each line's text, after its block marker and
/// without surrounding spaces, gets its own pair of markers. When every such
/// line is already wrapped, the markers are removed instead.
fn toggle_inline_per_line(text: &mut String, r: Range<usize>, marker: &str) -> Range<usize> {
    let selected = &text[r.clone()];
    let body = |line: &str| {
        let s = classify(line);
        let start = (s.indent + s.prefix).min(line.len());
        let content = &line[start..];
        if content.trim().is_empty() {
            return start..start; // nothing to format on this line
        }
        let lead = content.len() - content.trim_start().len();
        start + lead..start + content.trim_end().len()
    };
    let wrapped = |line: &str| {
        let b = &line[body(line)];
        b.len() >= marker.len() * 2
            && b.starts_with(marker)
            && b.ends_with(marker)
            // As for one line: "**bold**" is not italic, "***both***" is.
            && (marker != "*" || {
                let left = b.len() - b.trim_start_matches('*').len();
                let right = b.len() - b.trim_end_matches('*').len();
                left.min(right) % 2 == 1
            })
    };
    let lines: Vec<&str> = selected.split('\n').collect();
    let unwrap = lines.iter().filter(|l| !l[body(l)].is_empty()).all(|l| wrapped(l));
    let mut out = String::with_capacity(selected.len() + lines.len() * marker.len() * 2);
    for (i, line) in lines.iter().enumerate() {
        if i != 0 {
            out.push('\n');
        }
        let b = body(line);
        if b.is_empty() {
            out.push_str(line);
            continue;
        }
        out.push_str(&line[..b.start]);
        if unwrap {
            out.push_str(&line[b.start + marker.len()..b.end - marker.len()]);
        } else {
            out.push_str(marker);
            out.push_str(&line[b.clone()]);
            out.push_str(marker);
        }
        out.push_str(&line[b.end..]);
    }
    let start = r.start;
    text.replace_range(r, &out);
    selection_after(text, start..start + out.len())
}

pub(crate) fn insert_link(
    text: &mut String,
    selection: Range<usize>,
    pasted_url: Option<&str>,
) -> Range<usize> {
    let r = byte_range(text, selection);
    let label = &text[r.clone()];
    let (replacement, pick) = if let Some(url) = pasted_url {
        let replacement = link_markup(label, url);
        let end = replacement.len();
        (replacement, end..end)
    } else if is_web_url(label) {
        (link_markup("", label), 1..1)
    } else {
        let replacement = link_markup(label, "url");
        let start = replacement.len() - 4;
        (replacement, start..start + 3)
    };
    let start = r.start;
    text.replace_range(r, &replacement);
    selection_after(text, start + pick.start..start + pick.end)
}

/// Replace the selection with `s` and leave the caret after it.
pub(crate) fn insert_text(text: &mut String, selection: Range<usize>, s: &str) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = r.start;
    text.replace_range(r, s);
    let end = selection_after(text, start..start + s.len()).end;
    end..end
}

pub(crate) fn is_web_url(s: &str) -> bool {
    (s.strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://")))
    .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

pub(crate) fn insert_block(
    text: &mut String,
    selection: Range<usize>,
    block: &str,
) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = r.start;
    let before = &text[..start];
    let after = &text[r.end..];
    let newline = lines::newline_at(text, start).unwrap_or("\n");
    let block = lines::with_newlines(block, newline);
    // A blank line on both sides, except at the ends of the text.
    let pad = |empty, one, two| {
        if empty || two {
            String::new()
        } else if one {
            newline.to_owned()
        } else {
            newline.repeat(2)
        }
    };
    let left = pad(
        before.is_empty(),
        before.ends_with('\n'),
        before.ends_with("\n\n") || before.ends_with("\n\r\n"),
    );
    let rest = after.strip_prefix("\r\n").or_else(|| after.strip_prefix('\n'));
    let right = pad(
        after.is_empty(),
        rest.is_some(),
        rest.is_some_and(|rest| rest.starts_with('\n') || rest.starts_with("\r\n")),
    );
    let inserted = format!("{left}{block}{right}");
    text.replace_range(r, &inserted);
    selection_after(text, start + left.len()..start + left.len() + block.len())
}

/// The lines of the selection as a code block, or without one an empty block.
/// Selects the code in it.
pub(crate) fn code_block(text: &mut String, selection: Range<usize>, info: &str) -> Range<usize> {
    let mut r = byte_range(text, selection);
    if !r.is_empty() {
        r = lines::line_span(text, &r);
    }
    let newline = lines::newline_at(text, r.start).unwrap_or("\n");
    // The line break after them stays outside.
    let code = text[r.clone()].trim_end_matches('\r').to_owned();
    r.end = r.start + code.len();
    let (block, inside) = crate::notes::code::block(&code, info, newline);
    let chars = selection_after(text, r);
    let placed = insert_block(text, chars, &block);
    let start = byte_at(text, placed.start);
    selection_after(text, start + inside.start..start + inside.end)
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Lines {
    Heading(u8),
    /// Make the lines items of this kind, or plain when all of them are.
    List(List),
    /// Exactly this heading level (0 for none) and list; `None` leaves the
    /// lines' own.
    Style { heading: Option<u8>, list: Option<Option<List>> },
    /// Make the lines of plain text items of this kind; leave all others.
    Make(List),
    /// Move list items one level in or out ([`lists::shift`]).
    Indent,
    Outdent,
}

/// Which lines of `range` (from a line's start) a line command leaves as
/// they are: blank ones unless they are all the text selected, and those of
/// code, tables, dividers and pictures unless there is no text at all
/// (`always`: even then).
fn left_alone(text: &str, range: &Range<usize>, always: bool) -> Vec<bool> {
    let selected = &text[range.clone()];
    if !selected.contains('\n') && !always {
        return vec![false];
    }
    let doc = Doc::parse(text);
    let mut at = range.start;
    let (mut words, mut blanks) = (false, false);
    let kinds: Vec<(bool, bool)> = selected
        .split('\n')
        .map(|line| {
            let kind = doc.blocks.get(doc.block_at(at)).map(|b| &b.kind);
            at += line.len() + 1;
            let (text, blank) = (matches!(kind, Some(Kind::Text(_))), line.trim().is_empty());
            words |= text && !blank;
            blanks |= text && blank;
            (text, blank)
        })
        .collect();
    kinds.into_iter().map(|(text, blank)| if words { !text || blank } else { (blanks || always) && !text }).collect()
}

/// Whether `line` reads as the text it is, with no marker.
fn is_plain(line: &str) -> bool {
    matches!(&Doc::parse(line).blocks[..], [b] if matches!(&b.kind, Kind::Text(p) if p.style == LineStyle::default()))
}

/// Map both selection ends across prefix edits. A caret stays on the same
/// character of the line's contents when a toolbar action changes its marker.
/// In a selection of several lines, those that aren't text stay as they are.
pub(crate) fn format_lines(text: &mut String, selection: Range<usize>, op: Lines) -> Range<usize> {
    if matches!(op, Lines::Indent | Lines::Outdent) {
        return lists::shift(text, selection, matches!(op, Lines::Indent));
    }
    let r = byte_range(text, selection);
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let end = if !r.is_empty() && text[..r.end].ends_with('\n') {
        r.end - 1
    } else {
        text[r.end..].find('\n').map_or(text.len(), |n| r.end + n)
    };
    let selected = &text[start..end];
    let skip = left_alone(text, &(start..end), matches!(op, Lines::Style { .. } | Lines::Make(_)));
    let remove = matches!(op, Lines::List(kind) if selected.split('\n').zip(&skip).all(|(l, &skip)| skip || classify(l).kind.list() == Some(kind)));
    let mut number = 0;
    let mut out = String::new();
    let mut edits = Vec::new();
    let mut at = start;
    for (i, line) in selected.split('\n').enumerate() {
        if i != 0 {
            out.push('\n');
        }
        if skip[i] {
            out.push_str(line);
            at += line.len() + 1;
            continue;
        }
        number += 1;
        let Structure {
            indent,
            prefix,
            kind,
        } = classify(line);
        let para = super::paragraph_style(line);
        // Where the line changes.
        let base = match op {
            Lines::Heading(_) => para.indent,
            _ => indent,
        };
        let (old, new) = match op {
            Lines::Heading(n) => (
                if matches!(para.kind, Block::Heading(_)) {
                    para.prefix
                } else {
                    0
                },
                format!(
                    "{}{}",
                    "#".repeat(n.min(6) as usize),
                    if n == 0 { "" } else { " " }
                ),
            ),
            Lines::List(_) if remove => (prefix, String::new()),
            // Lines that already are tasks keep their checked state.
            Lines::List(List::Task) if kind.list() == Some(List::Task) => {
                out.push_str(line);
                at += line.len() + 1;
                continue;
            }
            Lines::List(k) => (prefix, k.prefix(number)),
            Lines::Style { heading, list } => {
                let own = if let Block::Heading(n) = para.kind { n } else { 0 };
                let (level, list) = (heading.unwrap_or(own).min(6), list.unwrap_or(kind.list()));
                if (level, list) == (own, kind.list()) {
                    out.push_str(line);
                    at += line.len() + 1;
                    continue;
                }
                let listed = indent + if kind.list().is_some() { prefix } else { 0 };
                let marker = match list {
                    // Its number, or its checkbox as it is.
                    _ if list == kind.list() => line[..listed].to_owned(),
                    Some(list) => format!("{}{}", &line[..indent], list.prefix(number)),
                    None => String::new(),
                };
                let contents = if own > 0 { para.indent + para.prefix } else { listed };
                let new = format!("{marker}{}{}", "#".repeat(level.into()), if level > 0 { " " } else { "" });
                let body = line.strip_suffix('\r').unwrap_or(line);
                // A heading's closing hashes go with it, and text stays text
                // without the marker before it (`## 1. Plan`).
                let end = if own > 0 && level == 0 { parse_line(body).content.end.max(contents) } else { body.len() };
                let rest = &body[contents..end];
                let text = if new.is_empty() && !is_plain(rest) { escape_line_start(rest) } else { rest.into() };
                out.push_str(&new);
                out.push_str(&text);
                out.push_str(&line[body.len()..]);
                edits.push((at, contents, new.len()));
                if text.len() > rest.len() {
                    let same = rest.bytes().zip(text.bytes()).take_while(|(a, b)| a == b).count();
                    edits.push((at + contents + same, 0, text.len() - rest.len()));
                }
                if end < body.len() {
                    edits.push((at + end, body.len() - end, 0));
                }
                at += line.len() + 1;
                continue;
            }
            Lines::Make(k) if kind == Block::Plain => (0, k.prefix(number)),
            _ => {
                out.push_str(line);
                at += line.len() + 1;
                continue;
            }
        };
        out.push_str(&line[..base]);
        out.push_str(&new);
        out.push_str(&line[base + old..]);
        edits.push((at + base, old, new.len()));
        at += line.len() + 1;
    }
    let shifted = |original: usize| {
        let mut offset = 0isize;
        for &(at, old, new) in &edits {
            if original < at {
                break;
            }
            if original <= at + old {
                return (at + new).saturating_add_signed(offset);
            }
            offset += new as isize - old as isize;
        }
        original.saturating_add_signed(offset)
    };
    let moved = shifted(r.start)..shifted(r.end);
    // Numbered by level, going on from the item above.
    let numbers = matches!(op, Lines::List(List::Number) | Lines::Style { list: Some(Some(List::Number)), .. });
    let before = (numbers && !remove).then(|| text.clone());
    text.replace_range(start..end, &out);
    let moved = selection_after(text, moved);
    match before {
        Some(before) => lists::numbered(&before, text, moved),
        None => moved,
    }
}

pub(crate) fn current_line(text: &str, cursor: usize) -> &str {
    let pos = byte_at(text, cursor);
    let start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let end = text[pos..].find('\n').map_or(text.len(), |n| pos + n);
    &text[start..end]
}

/// Checkpoint the undo history only when Markdown takes over the newline.
pub(crate) fn enter(
    text: &mut String,
    selection: Range<usize>,
    continue_lists: bool,
    before_edit: impl FnOnce(&str),
) -> Option<Range<usize>> {
    let r = byte_range(text, selection.clone());
    if !r.is_empty() {
        return None;
    }
    let pos = r.start;
    let start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let end = text[pos..].find('\n').map_or(text.len(), |n| pos + n);
    let line = &text[start..end];
    let b = classify(line);
    // Code has an Enter of its own (`notes::code`).
    if super::inside_code(&text[..start], line) {
        return None;
    }
    if !continue_lists {
        return None;
    }
    let kind = b.kind.list()?;
    if pos - start < b.indent + b.prefix {
        return None;
    }
    if line[b.indent + b.prefix..].trim().is_empty() {
        before_edit(text);
        if let Some(caret) = lists::step_out(text, selection.start) {
            return Some(caret);
        }
        text.replace_range(start..start + b.indent + b.prefix, "");
        return Some(selection_after(text, start..start));
    }
    let mark = &line[b.indent..b.indent + b.prefix];
    let next = match kind {
        List::Number => {
            let nums = mark.trim_end().trim_end_matches(['.', ')']);
            let k = nums.parse::<usize>().ok()?.checked_add(1)?;
            format!("{k}{} ", &mark[nums.len()..nums.len() + 1])
        }
        List::Task => format!("{} [ ] ", &mark[..1]),
        _ => mark.to_owned(),
    };
    let prefix = format!("{}{next}", &line[..b.indent]);
    let newline = if line.ends_with('\r') || text[..start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let insertion = format!("{newline}{prefix}");
    before_edit(text);
    text.insert_str(pos, &insertion);
    let cursor = pos + insertion.len();
    Some(selection_after(text, cursor..cursor))
}

pub(crate) fn toggle_task(text: &mut String, line_index: usize) -> bool {
    let mut offset = 0;
    let mut fence = super::Fences::default();
    for (idx, line) in text.split_inclusive('\n').enumerate() {
        let code = super::fenced_line(line, &mut fence);
        if idx == line_index {
            let b = classify(line);
            if code || !matches!(b.kind, Block::Item(List::Task, _)) {
                return false;
            }
            let pos = offset + b.indent + line[b.indent..].find('[').unwrap_or(0) + 1;
            let v = if &text[pos..pos + 1] == " " { "x" } else { " " };
            text.replace_range(pos..pos + 1, v);
            return true;
        }
        offset += line.len();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_tracks_multibyte_selections_across_lines() {
        let mut s = "🎓é\nβγ".to_owned();
        let range = format_lines(&mut s, 1..5, Lines::List(List::Number));
        assert_eq!(s, "1. 🎓é\n2. βγ");
        assert_eq!(&s[byte_range(&s, range.clone())], "é\n2. βγ");
        let restored = format_lines(&mut s, range, Lines::List(List::Number));
        assert_eq!(s, "🎓é\nβγ");
        assert_eq!(restored, 1..5);
        let styled = toggle_inline(&mut s, 3..5, "**");
        assert_eq!(s, "🎓é\n**βγ**");
        assert_eq!(toggle_inline(&mut s, styled, "**"), 3..5);
        assert_eq!(s, "🎓é\nβγ");
    }

    #[test]
    fn multi_line_bold_wraps_each_line_and_round_trips() {
        let mut s = "first\n- second\n\n  third ".to_owned();
        let all = 0..s.chars().count();
        let range = toggle_inline(&mut s, all, "**");
        assert_eq!(s, "**first**\n- **second**\n\n  **third** ");
        toggle_inline(&mut s, range, "**");
        assert_eq!(s, "first\n- second\n\n  third ");
        // A line holding only a block marker and spaces is left alone.
        for text in ["**first**\n> ", "first\n-   ", "**a**\n>   \n**b**"] {
            let mut s = text.to_owned();
            let all = 0..s.chars().count();
            toggle_inline(&mut s, all, "**");
        }
        let mut s = "**first**\n> ".to_owned();
        let all = 0..s.chars().count();
        toggle_inline(&mut s, all, "**");
        assert_eq!(s, "first\n> ");
        // Bold lines are not italic: Italic adds stars rather than removing them.
        let mut s = "**first**\n**second**".to_owned();
        let all = 0..s.chars().count();
        toggle_inline(&mut s, all, "*");
        assert_eq!(s, "***first***\n***second***");
        let all = 0..s.chars().count();
        toggle_inline(&mut s, all, "*");
        assert_eq!(s, "**first**\n**second**");
    }

    #[test]
    fn checklist_on_a_mixed_selection_keeps_checked_tasks() {
        let mut s = "- [x] done\nplain".to_owned();
        let all = 0..s.chars().count();
        format_lines(&mut s, all, Lines::List(List::Task));
        assert_eq!(s, "- [x] done\n- [ ] plain");
    }

    #[test]
    fn line_commands_leave_blank_lines_code_and_tables_alone() {
        let text = "one\n\ntwo\n```\nlet a;\n```\n| a |\n| --- |\n---\nthree";
        let mut s = text.to_owned();
        let all = 0..s.chars().count();
        let all = format_lines(&mut s, all, Lines::List(List::Number));
        assert_eq!(s, "1. one\n\n2. two\n```\nlet a;\n```\n| a |\n| --- |\n---\n3. three");
        // Blank lines between them don't keep the list from being taken off.
        let all = format_lines(&mut s, 0..all.end, Lines::List(List::Number));
        assert_eq!(s, text);
        format_lines(&mut s, all, Lines::Heading(2));
        assert_eq!(s, "## one\n\n## two\n```\nlet a;\n```\n| a |\n| --- |\n---\n## three");
        // Blank lines are changed where there is no other text, but not a
        // table beside them.
        let mut s = "| a |\n| --- |\n\n\n---".to_owned();
        let all = 0..s.chars().count();
        format_lines(&mut s, all, Lines::List(List::Bullet));
        assert_eq!(s, "| a |\n| --- |\n- \n- \n---");
        // Items nested in others count for themselves.
        let mut s = "- a\n  - b\n  - c\n---\n- d".to_owned();
        let all = 0..s.chars().count();
        format_lines(&mut s, all, Lines::List(List::Number));
        assert_eq!(s, "1. a\n    1. b\n    2. c\n---\n2. d");
        // What isn't selected stays nested too, as other apps read it.
        let mut s = "- a\n  - b\n    - [ ] c\n  more\n- d\n\t- e".to_owned();
        format_lines(&mut s, 2..2, Lines::List(List::Number));
        assert_eq!(s, "1. a\n    - b\n      - [ ] c\n    more\n- d\n\t- e");
        let mut s = "- b\n    ```\n    x\n    ```\n  - c\n  ~~~\n  y\n  ~~~".to_owned();
        format_lines(&mut s, 2..2, Lines::List(List::Number));
        assert_eq!(s, "1. b\n    ```\n    x\n    ```\n    - c\n    ~~~\n    y\n    ~~~");
        let mut s = "- d\n\t- e".to_owned();
        let end = s.chars().count();
        assert_eq!(format_lines(&mut s, end..end, Lines::List(List::Number)).end, end + 1);
        assert!(s.ends_with("- d\n\t1. e"), "{s}");
        // So do the ones the format painter makes numbers of.
        let mut s = "1. a\n- b\n  - c\n- d".to_owned();
        format_lines(&mut s, 7..7, Lines::Style { heading: Some(0), list: Some(Some(List::Number)) });
        assert_eq!(s, "1. a\n2. b\n    - c\n- d");
        // Choosing a list's look only starts lists where there is text.
        let make = |text: &str| {
            let mut s = text.to_owned();
            let all = 0..s.chars().count();
            format_lines(&mut s, all, Lines::Make(List::Bullet));
            s
        };
        assert_eq!(make("one\n\n2. two\n# three\n```\nfour\n```\nfive"), "- one\n\n2. two\n# three\n```\nfour\n```\n- five");
        assert_eq!(make(""), "- ");
        let mut code = "```\nlet a;\n```".to_owned();
        format_lines(&mut code, 5..5, Lines::Make(List::Bullet));
        assert_eq!(code, "```\nlet a;\n```");
        // An empty line chosen by itself does become an item.
        let mut s = "one\n\ntwo".to_owned();
        format_lines(&mut s, 4..4, Lines::List(List::Task));
        assert_eq!(s, "one\n- [ ] \ntwo");
    }

    #[test]
    fn links_escape_labels_and_destinations() {
        assert_eq!(link_markup("Array [index", "https://example.test"), "[Array \\[index](https://example.test)");
        assert_eq!(link_markup("x", "https://e.test/a_(b"), "[x](https://e.test/a_%28b)");
        let mut s = "Array [index".to_owned();
        insert_link(&mut s, 0..12, Some("https://example.test"));
        assert_eq!(super::super::link_at(&s, 2).as_deref(), Some("https://example.test"));
    }

    #[test]
    fn enter_continues_numbered_lists_and_exits_empty_checkbox() {
        let mut text = "📝\r\n  9) 講義".to_owned();
        let end = text.chars().count();
        let pos = enter(&mut text, end..end, true, |_| {}).unwrap();
        assert_eq!(text, "📝\r\n  9) 講義\r\n  10) ");
        assert_eq!(pos.start, text.chars().count());
        // An indented one goes a level out first.
        let mut blank = "  + [x] ".to_owned();
        assert_eq!(enter(&mut blank, 8..8, true, |_| {}), Some(6..6));
        assert_eq!(blank, "+ [x] ");
        assert_eq!(enter(&mut blank, 6..6, true, |_| {}), Some(0..0));
        assert!(blank.is_empty());
    }

    #[test]
    fn checklist_toggles_only_requested_line_outside_fences() {
        let mut s = "🎓\r\n  + [X] 選択\n~~~\n- [ ] demo\n~~~".to_owned();
        assert!(toggle_task(&mut s, 1));
        assert!(s.starts_with("🎓\r\n  + [ ] 選択\n"));
        assert!(!toggle_task(&mut s, 3));
        assert!(!toggle_task(&mut s, 999));
    }

    #[test]
    fn emphasis_preserves_other_marks_and_graphemes() {
        for selection in [3..3, 2..6, 0..8] {
            let mut text = "**word**".to_owned();
            toggle_inline(&mut text, selection, "*");
            assert_eq!(text, "***word***");
        }
        for word in ["शिक्षा", "แม่น้ำ", "cafe\u{301}"] {
            let mut text = word.to_owned();
            toggle_inline(&mut text, 2..2, "**");
            assert_eq!(text, format!("**{word}**"));
        }
    }

    #[test]
    fn paragraph_style_preserves_checkbox_state() {
        let original = "- [x] finished essay";
        let mut text = original.to_owned();
        let cursor = format_lines(&mut text, 8..8, Lines::Heading(2));
        assert_eq!(text, "- [x] ## finished essay");
        format_lines(&mut text, cursor, Lines::Heading(0));
        assert_eq!(text, original);
    }
}
