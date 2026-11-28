//! Markdown mutations. egui selections count Unicode scalar values; convert
//! to byte offsets only at the boundary where we splice a String.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

use super::{classify, Block, List, Structure};

pub(crate) fn byte_at(text: &str, at: usize) -> usize {
    text.char_indices().nth(at).map_or(text.len(), |(i, _)| i)
}

pub(crate) fn byte_range(text: &str, selection: Range<usize>) -> Range<usize> {
    let start = byte_at(text, selection.start.min(selection.end));
    start..start + byte_at(&text[start..], selection.end.abs_diff(selection.start))
}

fn selection_after(text: &str, bytes: Range<usize>) -> Range<usize> {
    let start = text[..bytes.start].chars().count();
    start..start + text[bytes].chars().count()
}

// Expand on grapheme boundaries so formatting never separates a base letter
// from its accents or vowel signs.
fn word_at(text: &str, cursor: usize) -> Option<Range<usize>> {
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

pub(crate) fn insert_link(
    text: &mut String,
    selection: Range<usize>,
    pasted_url: Option<&str>,
) -> Range<usize> {
    let r = byte_range(text, selection);
    let label = &text[r.clone()];
    let (replacement, pick) = if let Some(url) = pasted_url {
        let replacement = format!("[{label}]({url})");
        let end = replacement.len();
        (replacement, end..end)
    } else if is_web_url(label) {
        (format!("[]({label})"), 1..1)
    } else {
        let start = 3 + label.len();
        (format!("[{label}](url)"), start..start + 3)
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
    let pad = |empty, one, two| {
        if empty || two {
            ""
        } else if one {
            "\n"
        } else {
            "\n\n"
        }
    };
    let left = pad(
        before.is_empty(),
        before.ends_with('\n'),
        before.ends_with("\n\n"),
    );
    let right = pad(
        after.is_empty(),
        after.starts_with('\n'),
        after.starts_with("\n\n"),
    );
    let inserted = format!("{left}{block}{right}");
    text.replace_range(r, &inserted);
    selection_after(text, start + left.len()..start + left.len() + block.len())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Lines {
    Heading(u8),
    List(List),
    Indent,
    Outdent,
}

/// Map both selection ends across prefix edits. A caret stays on the same
/// character of the line's contents when a toolbar action changes its marker.
pub(crate) fn format_lines(text: &mut String, selection: Range<usize>, op: Lines) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = text[..r.start].rfind('\n').map_or(0, |n| n + 1);
    let end = if !r.is_empty() && text[..r.end].ends_with('\n') {
        r.end - 1
    } else {
        text[r.end..].find('\n').map_or(text.len(), |n| r.end + n)
    };
    let selected = &text[start..end];
    let remove = matches!(op, Lines::List(kind) if selected.split('\n').all(|l| classify(l).kind.list() == Some(kind)));
    let mut out = String::new();
    let mut edits = Vec::new();
    let mut at = start;
    for (i, line) in selected.split('\n').enumerate() {
        if i != 0 {
            out.push('\n');
        }
        let Structure {
            indent,
            prefix,
            kind,
        } = classify(line);
        let para = super::paragraph_style(line);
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
            Lines::List(k) => (prefix, k.prefix(i + 1)),
            Lines::Indent if kind.list().is_some() => (0, "  ".to_owned()),
            Lines::Outdent if kind.list().is_some() => (
                line.bytes().take(2).take_while(|b| *b == b' ').count(),
                String::new(),
            ),
            _ => {
                out.push_str(line);
                at += line.len() + 1;
                continue;
            }
        };
        let base = if matches!(op, Lines::Heading(_)) {
            para.indent
        } else if matches!(op, Lines::Indent | Lines::Outdent) {
            0
        } else {
            indent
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
    text.replace_range(start..end, &out);
    selection_after(text, moved)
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
    let r = byte_range(text, selection);
    if !r.is_empty() {
        return None;
    }
    let pos = r.start;
    let start = text[..pos].rfind('\n').map_or(0, |n| n + 1);
    let end = text[pos..].find('\n').map_or(text.len(), |n| pos + n);
    let line = &text[start..end];
    let b = classify(line);
    let prefix = if super::inside_code(&text[..start]) {
        let n = (pos - start).min(b.indent);
        line[..n].to_owned()
    } else {
        if !continue_lists {
            return None;
        }
        let kind = b.kind.list()?;
        if pos - start < b.indent + b.prefix {
            return None;
        }
        if line[b.indent + b.prefix..].trim().is_empty() {
            before_edit(text);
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
        format!("{}{next}", &line[..b.indent])
    };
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
    let mut fence = None;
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
    fn enter_continues_numbered_lists_and_exits_empty_checkbox() {
        let mut text = "📝\r\n  9) 講義".to_owned();
        let end = text.chars().count();
        let pos = enter(&mut text, end..end, true, |_| {}).unwrap();
        assert_eq!(text, "📝\r\n  9) 講義\r\n  10) ");
        assert_eq!(pos.start, text.chars().count());
        let mut blank = "  + [x] ".to_owned();
        assert_eq!(enter(&mut blank, 8..8, true, |_| {}), Some(0..0));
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
