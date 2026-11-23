//! Markdown mutations. egui selections count Unicode scalar values; convert
//! to byte offsets only at the boundary where we splice a String.
use std::ops::Range;

use super::{Block, List, Structure, classify};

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

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(crate) fn toggle_inline(text: &mut String, selection: Range<usize>, marker: &str) -> Range<usize> {
    let mut r = byte_range(text, selection);
    if marker.is_empty() { return selection_after(text, r); }
    if r.is_empty() && text[r.start..].chars().next().is_some_and(word) {
        r.start = text[..r.start].trim_end_matches(word).len();
        r.end = text.len() - text[r.end..].trim_start_matches(word).len();
    }
    if text[..r.start].ends_with(marker) && text[r.end..].starts_with(marker) {
        text.replace_range(r.end..r.end + marker.len(), "");
        text.replace_range(r.start - marker.len()..r.start, "");
        return selection_after(text, r.start-marker.len()..r.end-marker.len());
    }
    if r.len() >= marker.len()*2 && text[r.clone()].starts_with(marker) && text[r.clone()].ends_with(marker) {
        text.replace_range(r.end-marker.len()..r.end, "");
        text.replace_range(r.start..r.start+marker.len(), "");
        return selection_after(text, r.start..r.end-marker.len()*2);
    }
    text.insert_str(r.end, marker);
    text.insert_str(r.start, marker);
    selection_after(text, r.start+marker.len()..r.end+marker.len())
}

pub(crate) fn insert_link(text: &mut String, selection: Range<usize>, pasted_url: Option<&str>) -> Range<usize> {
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
        (format!("[{label}](url)"), start..start+3)
    };
    let start = r.start;
    text.replace_range(r, &replacement);
    selection_after(text, start+pick.start..start+pick.end)
}

pub(crate) fn is_web_url(s: &str) -> bool {
    (s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")))
        .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

pub(crate) fn insert_block(text: &mut String, selection: Range<usize>, block: &str) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = r.start;
    let before = &text[..start];
    let after = &text[r.end..];
    let pad = |empty, one, two| if empty || two { "" } else if one { "\n" } else { "\n\n" };
    let left = pad(before.is_empty(), before.ends_with('\n'), before.ends_with("\n\n"));
    let right = pad(after.is_empty(), after.starts_with('\n'), after.starts_with("\n\n"));
    let inserted = format!("{left}{block}{right}");
    text.replace_range(r, &inserted);
    selection_after(text, start+left.len()..start+left.len()+block.len())
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Lines { Heading(u8), List(List), Indent, Outdent }

/// Map both selection ends across prefix edits. A caret stays on the same
/// character of the line's contents when a toolbar action changes its marker.
pub(crate) fn format_lines(text: &mut String, selection: Range<usize>, op: Lines) -> Range<usize> {
    let r = byte_range(text, selection);
    let start = text[..r.start].rfind('\n').map_or(0, |n| n+1);
    let end = if !r.is_empty() && text[..r.end].ends_with('\n') { r.end-1 } else {
        text[r.end..].find('\n').map_or(text.len(), |n| r.end+n)
    };
    let selected = &text[start..end];
    let remove = matches!(op, Lines::List(kind) if selected.split('\n').all(|l| classify(l).kind.list() == Some(kind)));
    let mut out = String::new();
    let mut edits = Vec::new();
    let mut at = start;
    for (i, line) in selected.split('\n').enumerate() {
        if i != 0 { out.push('\n'); }
        let Structure { indent, prefix, kind } = classify(line);
        let (old, new) = match op {
            Lines::Heading(n) => (prefix, format!("{}{}", "#".repeat(n.min(6) as usize), if n == 0 { "" } else { " " })),
            Lines::List(_) if remove => (prefix, String::new()),
            Lines::List(k) => (prefix, k.prefix(i+1).to_owned()),
            Lines::Indent if kind.list().is_some() => (0, "  ".to_owned()),
            Lines::Outdent if kind.list().is_some() => (line.bytes().take(2).take_while(|b| *b==b' ').count(), String::new()),
            _ => { out.push_str(line); at+=line.len()+1; continue; }
        };
        let base = if matches!(op, Lines::Indent | Lines::Outdent) {0} else {indent};
        out.push_str(&line[..base]);
        out.push_str(&new);
        out.push_str(&line[base+old..]);
        edits.push((at+base,old,new.len()));
        at+=line.len()+1;
    }
    let shifted = |original: usize| {
        let mut offset = 0isize;
        for &(at,old,new) in &edits {
            if original < at {break;}
            if original <= at+old {return (at+new).saturating_add_signed(offset);}
            offset+= new as isize-old as isize;
        }
        original.saturating_add_signed(offset)
    };
    let moved = shifted(r.start)..shifted(r.end);
    text.replace_range(start..end, &out);
    selection_after(text,moved)
}

pub(crate) fn current_line(text: &str, cursor: usize) -> &str {
    let pos = byte_at(text, cursor);
    let start = text[..pos].rfind('\n').map_or(0, |n| n+1);
    let end = text[pos..].find('\n').map_or(text.len(), |n| pos+n);
    &text[start..end]
}

pub(crate) fn enter(text: &mut String, selection: Range<usize>) -> Option<Range<usize>> {
    let r = byte_range(text, selection);
    if !r.is_empty() {return None;}
    let pos = r.start;
    let start = text[..pos].rfind('\n').map_or(0,|n|n+1);
    let end = text[pos..].find('\n').map_or(text.len(),|n|pos+n);
    let line = &text[start..end];
    let b = classify(line);
    let prefix = if super::inside_code(&text[..start]) {
        let n = (pos-start).min(b.indent);
        line[..n].to_owned()
    } else {
        let kind = b.kind.list()?;
        if pos-start < b.indent+b.prefix {return None;}
        if line[b.indent+b.prefix..].trim().is_empty() {
            text.replace_range(start..start+b.indent+b.prefix, "");
            return Some(selection_after(text, start..start));
        }
        let mark = &line[b.indent..b.indent+b.prefix];
        let next = match kind {
            List::Number => {
                let nums=mark.trim_end().trim_end_matches(['.',')']);
                let k=nums.parse::<usize>().ok()?.checked_add(1)?;
                format!("{k}{} ", &mark[nums.len()..nums.len()+1])
            },
            List::Task => format!("{} [ ] ", &mark[..1]),
            _ => mark.to_owned(),
        };
        format!("{}{next}", &line[..b.indent])
    };
    let newline=if line.ends_with('\r') || text[..start].ends_with("\r\n") {"\r\n"} else {"\n"};
    let insertion=format!("{newline}{prefix}");
    text.insert_str(pos, &insertion);
    let cursor=pos+insertion.len();
    Some(selection_after(text,cursor..cursor))
}

pub(crate) fn toggle_task(text: &mut String, line_index: usize) -> bool {
    let mut offset=0;
    let mut fence=None;
    for (idx,line) in text.split_inclusive('\n').enumerate() {
        let code = super::fenced_line(line, &mut fence);
        if idx == line_index {
            let b=classify(line);
            if code || !matches!(b.kind,Block::Item(List::Task,_)) {return false;}
            let pos=offset+b.indent+line[b.indent..].find('[').unwrap_or(0)+1;
            let v=if &text[pos..pos+1]==" " {"x"} else {" "};
            text.replace_range(pos..pos+1,v);
            return true;
        }
        offset+=line.len();
    }
    false
}
